//! Integration tests for container lifecycle and notification delivery metrics:
//! - `cashpilot_container_lifecycle_total{action, service}`
//! - `cashpilot_notify_delivery_total{result}`
//! - `cashpilot_notify_last_success_timestamp`

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    routing::{delete, get, post},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_server_jobs::{NotifyConfig, ServerJobs, notify::push_alert};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn local_ip() -> std::net::IpAddr {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("10.255.255.255:1").unwrap();
    sock.local_addr().unwrap().ip()
}

async fn start_mock_worker(delete_404: Arc<std::sync::atomic::AtomicBool>) -> String {
    let del_flag = Arc::clone(&delete_404);
    let app = Router::new()
        .route(
            "/api/containers/{slug}/deploy",
            post(|| async { Json(json!({"status": "deployed", "container_id": "cid-1"})) }),
        )
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(|| async { Json(json!({"exists": false, "target": "none"})) })
                .post(|| async { Json(json!({"status": "deployed", "container_id": "cid-1"})) }),
        )
        .route(
            "/api/proxied/{slug}/{pid}/deploy",
            get(|| async { Json(json!({"exists": false, "target": "none"})) }).post(|| async {
                Json(json!({
                    "status": "deployed",
                    "container_id": "cid-proxy-1",
                    "exit": {"ip": "203.0.113.10", "country": "ES"}
                }))
            }),
        )
        .route(
            "/api/proxied/{slug}/{pid}",
            delete(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"detail": "worker busy"})),
                )
            }),
        )
        .route(
            "/api/containers/{slug}/start",
            post(|| async { Json(json!({"status": "started"})) }),
        )
        .route(
            "/api/containers/{slug}/stop",
            post(|| async { Json(json!({"status": "stopped"})) }),
        )
        .route(
            "/api/containers/{slug}/restart",
            post(|| async { Json(json!({"status": "restarted"})) }),
        )
        .route(
            "/api/containers/{slug}",
            delete(move || {
                let flag = Arc::clone(&del_flag);
                async move {
                    if flag.load(Ordering::SeqCst) {
                        (StatusCode::NOT_FOUND, Json(json!({"detail": "not found"})))
                    } else {
                        (StatusCode::OK, Json(json!({"status": "removed"})))
                    }
                }
            }),
        );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn start_mock_ntfy(status_code: Arc<AtomicU16>) -> String {
    let app = Router::new().route(
        "/topic",
        post(move || {
            let code = status_code.load(Ordering::SeqCst);
            async move { StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/topic")
}

async fn scrape_metrics(app: &Router) -> String {
    let resp = app
        .clone()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn metric_value(exposition: &str, line_prefix: &str) -> Option<f64> {
    exposition.lines().find_map(|line| {
        line.strip_prefix(line_prefix)
            .and_then(|rest| rest.trim().parse::<f64>().ok())
    })
}

async fn send_authed(
    app: &Router,
    method: &str,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8080")
        .header(header::ORIGIN, "http://127.0.0.1:8080")
        .header(header::COOKIE, format!("cashpilot_session={cookie}"));
    let req = if let Some(b) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(b.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn lifecycle_and_notify_metrics_record_exact_labels_and_reject_untrusted_client_labels() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let delete_404 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_url = start_mock_worker(Arc::clone(&delete_404)).await;

    let def_enc = store
        .fernet()
        .encrypt_value(r#"{"kind":"socks5","host":"10.0.0.9","port":1080,"label":"p1"}"#)
        .unwrap();
    // A worker takes commands only with its own confirmed key.
    let worker_key_enc = store
        .fernet()
        .encrypt_value("fixture-worker-key-metrics")
        .unwrap();
    let (worker_id, proxy_id): (i64, i64) = store
        .with_connection_mut(|conn| -> rusqlite::Result<(i64, i64)> {
            conn.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'alice', 'x', 'owner')",
                [],
            )?;
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, system_info, containers, api_key_enc, key_confirmed) \
                 VALUES ('box-m', ?1, 'box-m-cid', 'online', '2026-12-25T10:00:00Z', \
                 '{\"docker_available\":true,\"features\":[\"route_at_deploy\",\"proxied_isolation\"]}', '[]', ?2, 1)",
                [&worker_url, &worker_key_enc],
            )?;
            let wid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO proxies (definition_encrypted, state, created_at) VALUES (?1, 'active', '2026-12-25T10:00:00Z')",
                [&def_enc],
            )?;
            let pid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO custom_services (slug, definition_encrypted) VALUES ('my-custom-svc', 'x')",
                [],
            )?;
            Ok((wid, pid))
        })
        .unwrap();

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("fixture-secret-key-metrics-test"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: Some(Secret::new("fixture-fleet-key-metrics")),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: true,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    let cookie = routers.auth.sessions.create_token(1, "alice", Role::Owner);
    let app = routers.ui;

    // 1. Deploy, stop, start, restart, remove `honeygain`.
    let (s, b) = send_authed(
        &app,
        "POST",
        &format!("/api/deploy/honeygain?worker_id={worker_id}"),
        &cookie,
        Some(json!({"env": {"HONEYGAIN_EMAIL": "fixture@example.com", "HONEYGAIN_PASSWORD": "fixture-password"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "deploy: {b}");

    for (method, path) in [
        (
            "POST",
            format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        ),
        (
            "POST",
            format!("/api/services/honeygain/start?worker_id={worker_id}"),
        ),
        (
            "POST",
            format!("/api/services/honeygain/restart?worker_id={worker_id}"),
        ),
        (
            "DELETE",
            format!("/api/services/honeygain?worker_id={worker_id}"),
        ),
    ] {
        let (st, body) = send_authed(&app, method, &path, &cookie, None).await;
        assert_eq!(st, StatusCode::OK, "{method} {path}: {body}");
    }

    // 2. Client-supplied unknown slug must NEVER appear as a Prometheus label.
    let (st_untrusted, _) = send_authed(
        &app,
        "POST",
        &format!("/api/stop/untrusted-client-injected-slug?worker_id={worker_id}"),
        &cookie,
        None,
    )
    .await;
    assert_eq!(st_untrusted, StatusCode::OK);

    // 2b. Custom service keeps its own slug in the Prometheus label (NOT "unknown").
    let (st_custom, body_custom) = send_authed(
        &app,
        "POST",
        &format!("/api/stop/my-custom-svc?worker_id={worker_id}"),
        &cookie,
        None,
    )
    .await;
    assert_eq!(st_custom, StatusCode::OK, "custom stop: {body_custom}");

    // 2c. Proxy deploy increments deploy metric; pending proxy removal increments remove metric.
    let before_proxy = scrape_metrics(&app).await;
    let dep_before = metric_value(
        &before_proxy,
        "cashpilot_container_lifecycle_total{action=\"deploy\",service=\"honeygain\"}",
    )
    .unwrap_or(0.0);
    let rem_before = metric_value(
        &before_proxy,
        "cashpilot_container_lifecycle_total{action=\"remove\",service=\"honeygain\"}",
    )
    .unwrap_or(0.0);

    let (st_pdep, body_pdep) = send_authed(
        &app,
        "POST",
        &format!("/api/deploy/honeygain?worker_id={worker_id}"),
        &cookie,
        Some(json!({
            "env": {"HONEYGAIN_EMAIL": "fixture@example.com", "HONEYGAIN_PASSWORD": "fixture-password"},
            "route": proxy_id,
            "route_acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st_pdep, StatusCode::OK, "proxy deploy: {body_pdep}");

    // Trigger pending proxy removal (direct DELETE 404 -> fallback to routed remove_all -> "removing").
    delete_404.store(true, Ordering::SeqCst);
    let (st_prem, body_prem) = send_authed(
        &app,
        "DELETE",
        &format!("/api/services/honeygain?worker_id={worker_id}"),
        &cookie,
        None,
    )
    .await;
    delete_404.store(false, Ordering::SeqCst);
    assert_eq!(st_prem, StatusCode::OK, "pending proxy remove: {body_prem}");

    // 2d. Worker-command deploy increments deploy metric for `honeygain`.
    let before_wcmd = metric_value(
        &scrape_metrics(&app).await,
        "cashpilot_container_lifecycle_total{action=\"deploy\",service=\"honeygain\"}",
    )
    .unwrap_or(0.0);
    let (st_wcmd, body_wcmd) = send_authed(
        &app,
        "POST",
        &format!("/api/workers/{worker_id}/command"),
        &cookie,
        Some(json!({
            "command": "deploy",
            "slug": "honeygain",
            "spec": {
                "image": "honeygain/honeygain:latest",
                "container_name": "cashpilot-honeygain",
                "env": {"HONEYGAIN_EMAIL": "fixture@example.com"}
            }
        })),
    )
    .await;
    assert_eq!(
        st_wcmd,
        StatusCode::OK,
        "worker-command deploy: {body_wcmd}"
    );

    let text = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &text,
            "cashpilot_container_lifecycle_total{action=\"deploy\",service=\"honeygain\"}"
        )
        .unwrap_or(0.0)
            >= dep_before + 2.0,
        "proxy deploy + worker-command deploy did not both increment deploy metric"
    );
    assert!(
        metric_value(
            &text,
            "cashpilot_container_lifecycle_total{action=\"deploy\",service=\"honeygain\"}"
        )
        .unwrap_or(0.0)
            >= before_wcmd + 1.0,
        "worker-command deploy did not increment deploy metric"
    );
    assert!(
        metric_value(
            &text,
            "cashpilot_container_lifecycle_total{action=\"remove\",service=\"honeygain\"}"
        )
        .unwrap_or(0.0)
            >= rem_before + 1.0,
        "pending proxy removal did not increment remove metric"
    );
    assert!(
        metric_value(
            &text,
            "cashpilot_container_lifecycle_total{action=\"stop\",service=\"my-custom-svc\"}"
        )
        .unwrap_or(0.0)
            >= 1.0,
        "custom service should keep its slug in container_lifecycle_total:\n{text}"
    );
    for action in ["deploy", "stop", "start", "restart", "remove"] {
        let prefix = format!(
            "cashpilot_container_lifecycle_total{{action=\"{action}\",service=\"honeygain\"}}"
        );
        assert!(
            metric_value(&text, &prefix).unwrap_or(0.0) >= 1.0,
            "missing {prefix} in:\n{text}"
        );
    }
    assert!(
        !text
            .lines()
            .filter(|l| l.starts_with("cashpilot_container_lifecycle_total"))
            .any(|l| l.contains("untrusted-client-injected-slug")),
        "client-supplied unknown slug leaked into container_lifecycle_total:\n{text}"
    );
    assert!(
        metric_value(
            &text,
            "cashpilot_container_lifecycle_total{action=\"stop\",service=\"unknown\"}"
        )
        .unwrap_or(0.0)
            >= 1.0,
        "unknown slug should fold to service=\"unknown\" in:\n{text}"
    );

    // 3a. Notify delivery with NO channel configured must NOT increment notify_delivery_total.
    let read_settings = || {
        ServerSettings::read(&Env::from_pairs([(
            "CASHPILOT_DATA_DIR",
            dir.path().to_str().unwrap(),
        )]))
        .settings
        .unwrap()
    };
    let jobs_no_channel = ServerJobs::new(
        (*store).clone(),
        read_settings(),
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let before_none = scrape_metrics(&app).await;
    let err_before_none = metric_value(
        &before_none,
        "cashpilot_notify_delivery_total{result=\"error\"}",
    )
    .unwrap_or(0.0);
    let succ_before_none = metric_value(
        &before_none,
        "cashpilot_notify_delivery_total{result=\"success\"}",
    )
    .unwrap_or(0.0);
    let alert_id_0: i64 = store
        .with_connection_mut(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'honeygain-0', 'm')",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();
    let now = Utc::now();
    let _ = push_alert(
        &jobs_no_channel,
        "collector",
        "honeygain-0",
        "Title",
        "Body",
        alert_id_0,
        None,
        now,
    )
    .await;
    let after_none = scrape_metrics(&app).await;
    assert_eq!(
        metric_value(
            &after_none,
            "cashpilot_notify_delivery_total{result=\"error\"}"
        )
        .unwrap_or(0.0),
        err_before_none,
        "no-channel push must not increment error metric"
    );
    assert_eq!(
        metric_value(
            &after_none,
            "cashpilot_notify_delivery_total{result=\"success\"}"
        )
        .unwrap_or(0.0),
        succ_before_none,
        "no-channel push must not increment success metric"
    );

    // 3b. Notify delivery metrics: error then success.
    let ntfy_status = Arc::new(AtomicU16::new(500));
    let ntfy_url = start_mock_ntfy(Arc::clone(&ntfy_status)).await;
    let jobs = ServerJobs::new(
        (*store).clone(),
        read_settings(),
        HttpClient::default(),
        EndpointOverrides::new(),
    )
    .with_notify(NotifyConfig::default().with_ntfy(ntfy_url));

    let alert_id: i64 = store
        .with_connection_mut(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'honeygain', 'm')",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    let ok_err = push_alert(
        &jobs,
        "collector",
        "honeygain",
        "Title",
        "Body",
        alert_id,
        None,
        now,
    )
    .await;
    assert!(!ok_err);

    let after_err = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &after_err,
            "cashpilot_notify_delivery_total{result=\"error\"}"
        )
        .unwrap_or(0.0)
            >= 1.0,
        "expected error delivery count in:\n{after_err}"
    );

    // Now switch mock ntfy to 200 OK.
    ntfy_status.store(200, Ordering::SeqCst);
    let alert_id_2: i64 = store
        .with_connection_mut(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'honeygain-2', 'm')",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();
    let ok_succ = push_alert(
        &jobs,
        "collector",
        "honeygain-2",
        "Title",
        "Body",
        alert_id_2,
        None,
        now,
    )
    .await;
    assert!(ok_succ);

    let after_ok = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &after_ok,
            "cashpilot_notify_delivery_total{result=\"success\"}"
        )
        .unwrap_or(0.0)
            >= 1.0,
        "expected success delivery count in:\n{after_ok}"
    );
    let ts = metric_value(&after_ok, "cashpilot_notify_last_success_timestamp").unwrap_or(0.0);
    assert!(
        ts >= (now.timestamp() as f64) - 5.0,
        "expected notify_last_success_timestamp to advance, got {ts}"
    );
}
