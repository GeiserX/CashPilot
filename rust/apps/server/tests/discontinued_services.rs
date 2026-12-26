//! HTTP route tests for discontinued (`status: dead`) services in `cashpilot-server`:
//! - POST /api/config creates no deployment row for a dead service
//! - GET /api/services/deployed sets `discontinued: true`, forces false/empty error flags,
//!   skips drift and `image_outdated`, and preserves balances on container, external, and missing rows
//! - GET /api/credentials/health and `rejected_credentials` exclude dead services
//! - GET /api/collector-alerts hides collector/account_disabled/notice/flatline for dead services
//!   while keeping `payout` visible

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::DeviceMasks;
use cashpilot_server::router::{ServerRouterConfig, build_routers_with_live_state};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{LiveBellEntry, ServerJobs};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use tower::ServiceExt;

fn build_live_app_with_loopback(
    dir: &std::path::Path,
    fixed_now: Option<chrono::DateTime<Utc>>,
    allow_loopback: bool,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
    );
    let owner_token = "owner-fixture-token-1234567890";
    let routers = build_routers_with_live_state(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("signing-key-fixture-0123456789abcdef0123456789abcdef"),
            bearer: BearerKeys {
                admin: Some(Secret::new(owner_token)),
                readonly: Some(Secret::new("readonly-fixture-token-1234567890")),
                fleet: Some(Secret::new("fleet-fixture-token-123456")),
                metrics: None,
            },
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            session_epoch: 0.0,
            metrics_enabled: true,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: Some(jobs.rates.clone()),
            fixed_now,
        },
        allow_loopback,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap();
    (store, jobs, routers.ui, owner_token.to_owned())
}

fn build_live_app(
    dir: &std::path::Path,
    fixed_now: Option<chrono::DateTime<Utc>>,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    build_live_app_with_loopback(dir, fixed_now, false)
}

async fn send_json(
    app: Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn post_config_does_not_create_deployment_for_dead_service() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), None);

    let (status, _) = send_json(
        app,
        Method::POST,
        "/api/config",
        &token,
        Some(json!({
            "data": {
                "repocket_email": "user@example.test",
                "repocket_password": "fixture",
                "honeygain_email": "user@example.test",
                "honeygain_password": "fixture"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let deps = store.list_deployments().unwrap();
    assert!(
        deps.iter().any(|d| d.slug == "honeygain"),
        "active service config save must create external deployment row"
    );
    assert!(
        deps.iter().all(|d| d.slug != "repocket"),
        "dead service config save must NOT create a deployment row: {deps:?}"
    );
}

#[tokio::test]
async fn api_services_deployed_marks_dead_services_across_all_row_kinds_and_keeps_balance() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, jobs, app, token) = build_live_app(dir.path(), Some(now));

    let seen_at = "2026-12-24 11:59:30";
    let worker_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied": [],
        "proxied_listed": true,
        "routes_read": true,
    });
    let worker_containers = json!([
        {
            "slug": "repocket",
            "name": "cashpilot-repocket",
            "status": "running",
            "image": "repocket/repocket:old",
            "cpu_percent": 0.5,
            "memory_mb": 32.0,
            "deployed_by": "worker",
            "instance": 1,
            "fatal": "account_disabled",
            "shape": {
                "network_mode": "host",
                "privileged": true,
                "cap_add": ["SYS_ADMIN"]
            }
        }
    ]);

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (1, 'watchtower', 'http://127.0.0.1:18081', 'online', 'cid-wt', ?1, ?2, ?3)",
            params![seen_at, worker_info.to_string(), worker_containers.to_string()],
        )
        .unwrap();
        // External dead service (iproyal) and confirmed-missing dead service (peer2profit).
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status, deployed_at) VALUES \
             ('iproyal', '', 'external', '2026-12-01 00:00:00'), \
             ('peer2profit', 'cid-p2p', 'running', '2026-12-01 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES \
             ('peer2profit', 1, '', '2026-12-01 00:00:00')",
            [],
        )
        .unwrap();
        // Historical balances for all three dead services.
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id, created_at) VALUES \
             ('repocket', 0.15, 'USD', '2026-12-01', 'server', '', '2026-12-01 00:00:00'), \
             ('iproyal', 2.40, 'USD', '2026-12-01', 'server', '', '2026-12-01 00:00:00'), \
             ('peer2profit', 4.80, 'USD', '2026-12-01', 'server', '', '2026-12-01 00:00:00')",
            [],
        )
        .unwrap();
    });

    // Seed collector, notice, and account_disabled alerts for all three dead services.
    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            for slug in ["repocket", "iproyal", "peer2profit"] {
                ns.record_alert(&StoreAlert::new("collector", slug, "403 Forbidden"), now)?;
                ns.record_alert(&StoreAlert::new("notice", slug, "old notice"), now)?;
                ns.record_alert(&StoreAlert::new("account_disabled", slug, "disabled"), now)?;
            }
            Ok::<_, cashpilot_notification_store::Error>(())
        })
        .unwrap();
    jobs.fleet.mark_collection_finished();
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![
            LiveBellEntry::simple("collector", "repocket", "403 Forbidden"),
            LiveBellEntry::simple("notice", "repocket", "old notice"),
            LiveBellEntry::simple("collector", "iproyal", "403 Forbidden"),
            LiveBellEntry::simple("notice", "iproyal", "old notice"),
            LiveBellEntry::simple("collector", "peer2profit", "403 Forbidden"),
        ],
        &jobs.catalog,
    );

    let (status, body) = send_json(app, Method::GET, "/api/services/deployed", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().expect("deployed list must be an array");

    for (slug, expected_status, expected_balance) in [
        ("repocket", "running", 0.15),
        ("iproyal", "external", 2.40),
        ("peer2profit", "missing", 4.80),
    ] {
        let row = rows
            .iter()
            .find(|r| r["slug"] == slug)
            .unwrap_or_else(|| panic!("missing row for {slug} in {rows:?}"));
        assert_eq!(row["container_status"], expected_status);
        assert_eq!(row["discontinued"], true);
        assert_eq!(row["balance"], expected_balance);
        assert_eq!(row["balance_known"], true);
        assert_eq!(row["collector_disconnected"], false);
        assert_eq!(row["collector_needs_setup"], false);
        assert_eq!(row["account_disabled"], false);
        assert_eq!(row["collector_notice"], "");
        if expected_status == "running" {
            assert_eq!(row["image_outdated"], false);
            let inst = &row["instance_details"][0];
            assert!(
                inst.get("drift").is_none(),
                "discontinued container must not report drift: {inst:?}"
            );
        }
    }
}

#[tokio::test]
async fn api_credentials_health_excludes_dead_services() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    store
        .set_config("repocket_email", "user@example.test")
        .unwrap();
    store.set_config("repocket_password", "fixture").unwrap();
    store
        .set_config("honeygain_email", "user@example.test")
        .unwrap();
    store.set_config("honeygain_password", "fixture").unwrap();

    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            let mut rp = StoreAlert::new("collector", "repocket", "403 Forbidden");
            rp.category = Some("auth");
            ns.record_alert(&rp, now)?;
            let mut hg = StoreAlert::new("collector", "honeygain", "401 Unauthorized");
            hg.category = Some("auth");
            ns.record_alert(&hg, now)?;
            Ok::<_, cashpilot_notification_store::Error>(())
        })
        .unwrap();

    let (status, body) = send_json(app, Method::GET, "/api/credentials/health", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body
        .as_array()
        .expect("credentials health must be an array");
    assert!(
        rows.iter().all(|r| r["service"] != "repocket"),
        "dead service must not appear in credentials health: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r["service"] == "honeygain" && r["status"] == "likely_expired"),
        "active rejected service must appear as likely_expired: {rows:?}"
    );
}

#[tokio::test]
async fn api_collector_alerts_hides_dead_errors_but_keeps_payout() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, jobs, app, token) = build_live_app(dir.path(), Some(now));

    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            ns.record_alert(
                &StoreAlert::new("account_disabled", "repocket", "disabled"),
                now,
            )?;
            ns.record_alert(&StoreAlert::new("collector", "repocket", "403"), now)?;
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, detected_at, confirmed) \
                 VALUES ('repocket', 5.0, 'USD', '2026-12-20 00:00:00', 0)",
                [],
            )
            .unwrap();
            Ok::<_, cashpilot_notification_store::Error>(())
        })
        .unwrap();

    jobs.fleet.mark_collection_finished();
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![
            LiveBellEntry::simple("collector", "repocket", "403 Forbidden"),
            LiveBellEntry::simple("notice", "repocket", "old notice"),
            LiveBellEntry::simple("flatline", "repocket", "flatline"),
            LiveBellEntry::simple("", "repocket", "empty kind"),
            LiveBellEntry::simple("collector", "honeygain", "timeout"),
        ],
        &jobs.catalog,
    );

    let (status, body) = send_json(app, Method::GET, "/api/collector-alerts", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let alerts = body["alerts"].as_array().expect("alerts must be an array");
    let rp_kinds: Vec<&str> = alerts
        .iter()
        .filter(|a| a["platform"] == "repocket")
        .filter_map(|a| a["kind"].as_str())
        .collect();
    assert_eq!(
        rp_kinds,
        vec!["payout"],
        "only payout alerts may stay visible for a dead service; got {alerts:?}"
    );
    assert!(
        alerts
            .iter()
            .any(|a| a["platform"] == "honeygain" && a["kind"] == "collector"),
        "active service collector alert must stay visible"
    );
}

#[tokio::test]
async fn api_collector_alerts_filters_stored_container_proxied_stall_and_missing_for_dead() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            for (kind, subj) in [
                ("container", "repocket"),
                ("proxied", "cashpilot-repocket-p3@1"),
                ("proxied", "cashpilot-tunnel-repocket-p3@1"),
                ("stall", "cashpilot-repocket@1"),
                ("stall", "cashpilot-repocket-2@1"),
                ("stall", "cashpilot-repocket-p3@1"),
                ("missing", "repocket"),
                ("container", "honeygain"),
                ("proxied", "cashpilot-honeygain-p3@1"),
                ("proxied", "cashpilot-tunnel-p3@1"),
                ("stall", "cashpilot-honeygain@1"),
            ] {
                ns.record_alert(&StoreAlert::new(kind, subj, "fixture alert"), now)?;
            }
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, detected_at, confirmed) \
                 VALUES ('repocket', 5.0, 'USD', '2026-12-20 00:00:00', 0)",
                [],
            )
            .unwrap();
            Ok::<_, cashpilot_notification_store::Error>(())
        })
        .unwrap();

    let (status, body) = send_json(app, Method::GET, "/api/collector-alerts", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let alerts = body["alerts"].as_array().expect("alerts must be an array");
    let pairs: std::collections::BTreeSet<(&str, &str)> = alerts
        .iter()
        .filter_map(|a| Some((a["kind"].as_str()?, a["platform"].as_str()?)))
        .collect();

    for hidden in [
        ("container", "repocket"),
        ("proxied", "cashpilot-repocket-p3"),
        ("proxied", "cashpilot-tunnel-repocket-p3"),
        ("stall", "cashpilot-repocket"),
        ("stall", "cashpilot-repocket-2"),
        ("stall", "cashpilot-repocket-p3"),
        ("missing", "repocket"),
    ] {
        assert!(
            !pairs.contains(&hidden),
            "dead service stored alert {hidden:?} must be hidden; got {pairs:?}"
        );
    }
    for shown in [
        ("payout", "repocket"),
        ("container", "honeygain"),
        ("proxied", "cashpilot-honeygain-p3"),
        ("proxied", "cashpilot-tunnel-p3"),
        ("stall", "cashpilot-honeygain"),
    ] {
        assert!(
            pairs.contains(&shown),
            "active/shared/payout alert {shown:?} must stay visible; got {pairs:?}"
        );
    }
}

#[tokio::test]
async fn api_workers_includes_deployed_slugs_for_offline_detection() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (7, 'offline-box', 'http://127.0.0.1:18087', 'offline', 'cid-7', '2026-12-20 00:00:00', '{}', '[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
             VALUES ('repocket', 7, '', '2026-12-20 00:00:00'), ('honeygain', 7, '', '2026-12-20 00:00:00')",
            [],
        )
        .unwrap();
        // iproyal has no deployment record left, only its copy behind a proxy.
        conn.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (4, 7, 'iproyal'), (4, 7, 'repocket')",
            [],
        )
        .unwrap();
    });

    let (status, body) = send_json(app, Method::GET, "/api/workers", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let workers = body.as_array().expect("workers must be an array");
    let w = workers
        .iter()
        .find(|w| w["id"] == 7)
        .expect("offline worker must be listed");
    assert_eq!(
        w["deployed_slugs"],
        json!(["honeygain", "iproyal", "repocket"])
    );
}

#[tokio::test]
async fn api_services_deployed_keeps_discontinued_row_when_only_proxied_copy_remains() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    let info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "proxied": [
            {"proxy_id": 7, "slug": "repocket", "name": "cashpilot-repocket-p7", "status": "running"},
            {"proxy_id": 8, "slug": "iproyal", "name": "cashpilot-iproyal-p8", "status": "missing", "tunnel_shared": false, "tunnel_status": "running"},
            // None of these may add a row: an active service, a copy that is gone,
            // and a service that already has the row of its container.
            {"proxy_id": 9, "slug": "honeygain", "name": "cashpilot-honeygain-p9", "status": "running"},
            {"proxy_id": 9, "slug": "packetshare", "name": "cashpilot-packetshare-p9", "status": "missing", "tunnel_shared": true, "tunnel_status": "running"},
            {"proxy_id": 9, "slug": "speedshare", "name": "cashpilot-speedshare-p9", "status": "running"}
        ]
    });
    let containers = json!([
        {"slug": "speedshare", "name": "cashpilot-speedshare", "status": "running", "deployed_by": "worker", "instance": 1}
    ]);
    let offline_info =
        json!({"proxied": [{"proxy_id": 9, "slug": "gaganode", "status": "running"}]});
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (3, 'box-offline', 'http://127.0.0.1:18083', 'offline', 'cid-3', '2026-12-20 11:59:30', ?1, '[]')",
            params![offline_info.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (2, 'box-proxied', 'http://127.0.0.1:18082', 'online', 'cid-2', '2026-12-24 11:59:30', ?1, ?2)",
            params![info.to_string(), containers.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id, created_at) \
             VALUES ('repocket', 1.25, 'USD', '2026-12-01', 'server', '', '2026-12-01 00:00:00')",
            [],
        )
        .unwrap();
    });

    let (status, body) = send_json(app, Method::GET, "/api/services/deployed", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().expect("deployed list must be an array");
    let rp = rows
        .iter()
        .find(|r| r["slug"] == "repocket")
        .unwrap_or_else(|| panic!("missing proxied-only repocket row: {rows:?}"));
    assert_eq!(rp["discontinued"], true);
    assert_eq!(rp["container_status"], "stopped");
    assert_eq!(rp["instances"], 0);
    assert_eq!(rp["instance_details"], json!([]));
    assert_eq!(rp["balance"], 1.25);
    assert_eq!(rp["balance_known"], true);
    assert_eq!(rp["collector_disconnected"], false);
    assert!(
        rows.iter()
            .any(|r| r["slug"] == "iproyal" && r["discontinued"] == true),
        "legacy per-service tunnel must keep iproyal row: {rows:?}"
    );
    let mut slugs: Vec<&str> = rows.iter().filter_map(|r| r["slug"].as_str()).collect();
    slugs.sort_unstable();
    assert_eq!(slugs, ["iproyal", "repocket", "speedshare"]);
}

#[tokio::test]
async fn svc_remove_clears_reported_proxied_copy_when_no_proxied_error() {
    let left = proxied_slugs_after_remove(json!({"status": "removed"})).await;
    assert_eq!(left, ["honeygain"]);
}

#[tokio::test]
async fn svc_remove_keeps_reported_proxied_copy_when_the_worker_could_not_remove_it() {
    let left = proxied_slugs_after_remove(
        json!({"status": "removed", "proxied_error": "a proxied copy is still there"}),
    )
    .await;
    assert_eq!(left, ["repocket", "honeygain"]);
}

/// Removes `repocket` on a worker that gives `answer`, and returns the proxied
/// copies the stored report of that worker still lists.
async fn proxied_slugs_after_remove(answer: Value) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("192.0.2.1:9").unwrap();
    let ip = sock.local_addr().unwrap().ip();
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let worker = Router::new().route(
            "/api/containers/repocket",
            axum::routing::delete(move || async move { axum::Json(answer) }),
        );
        axum::serve(listener, worker).await.unwrap();
    });
    let worker_url = format!("http://{addr}");
    let info = json!({
        "docker_available": true,
        "proxied": [
            {"proxy_id": 7, "slug": "repocket", "name": "cashpilot-repocket-p7", "status": "running"},
            {"proxy_id": 7, "slug": "honeygain", "name": "cashpilot-honeygain-p7", "status": "running"}
        ]
    });
    let enc_key = store.fernet().encrypt_value("worker-fixture-key").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers, api_key_enc, key_confirmed) \
             VALUES (1, 'box-a', ?1, 'online', 'cid-1', '2026-12-24 11:59:30', ?2, '[]', ?3, 1)",
            params![worker_url, info.to_string(), enc_key],
        )
        .unwrap();
    });

    let (status, body) = send_json(
        app,
        Method::DELETE,
        "/api/services/repocket?worker_id=1",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "remove body: {body}");

    let updated_raw: String = store.with_connection(|conn| {
        conn.query_row("SELECT system_info FROM workers WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap()
    });
    let updated: Value = serde_json::from_str(&updated_raw).unwrap();
    updated["proxied"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["slug"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn image_updates_skip_dead_services_in_targets_and_bell() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(now));

    let info = json!({"docker_available": true, "features": ["image_updates"]});
    let containers = json!([
        {"slug": "repocket", "deployed_by": "worker", "status": "running"},
        {"slug": "honeygain", "deployed_by": "worker", "status": "running"}
    ]);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (1, 'box-a', 'http://127.0.0.1:18081', 'online', 'cid-1', '2026-12-24 11:59:30', ?1, ?2)",
            params![info.to_string(), containers.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO image_updates (worker_id, slug, result, old_image, new_image, old_digest, new_digest, detail) VALUES \
             (1, 'repocket', 'available', 'repocket:old', 'repocket:new', '', '', ''), \
             (1, 'honeygain', 'available', 'honeygain:old', 'honeygain:new', '', '', '')",
            [],
        )
        .unwrap();
    });
    store
        .set_config(
            "image_updates",
            r#"{"mode":"notify","workers":{},"services":{}}"#,
        )
        .unwrap();

    let (status, body) =
        send_json(app.clone(), Method::GET, "/api/image-updates", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let targets: Vec<&str> = body["services"]
        .as_array()
        .expect("services array")
        .iter()
        .filter_map(|s| s["slug"].as_str())
        .collect();
    assert_eq!(targets, vec!["honeygain"]);

    // Trigger a bell refresh by saving settings (PUT /api/image-updates) then read /api/collector-alerts.
    let (put_status, put_body) = send_json(
        app.clone(),
        Method::PUT,
        "/api/image-updates",
        &token,
        Some(json!({"mode": "notify", "hour": 3, "workers": {}, "services": {}})),
    )
    .await;
    assert_eq!(put_status, StatusCode::OK, "put body: {put_body}");

    let (alert_status, alert_body) =
        send_json(app, Method::GET, "/api/collector-alerts", &token, None).await;
    assert_eq!(alert_status, StatusCode::OK);
    let img_platforms: Vec<&str> = alert_body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["kind"] == "image_update")
        .filter_map(|a| a["platform"].as_str())
        .collect();
    assert!(
        img_platforms.iter().all(|p| *p != "Repocket"),
        "dead service must not appear in image_update bell: {img_platforms:?}"
    );
    assert!(
        img_platforms.contains(&"Honeygain"),
        "active service must appear in image_update bell: {img_platforms:?}"
    );
}

async fn send_text(app: Router, uri: &str, token: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn discontinued_cashout_adjusts_all_readers_and_reverts_on_undo() {
    let dir = tempfile::tempdir().unwrap();
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 12, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));

    // Seed discontinued service `repocket` across two accounts/workers ($9 + $6 = $15 on 2026-06-10)
    // and live service `honeygain` ($20 on 2026-06-10).
    let pending_id: i64 = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('rp-srv', 'repocket', 'server', '', 0),
                    ('rp-w1', 'repocket', 'worker-1', '11111111-1111-4111-8111-111111111111', 0),
                    ('hg-srv', 'honeygain', 'server', '', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
             VALUES ('repocket', 9.0, 'USD', '2026-06-10', 1.0, 'server', ''),
                    ('repocket', 6.0, 'USD', '2026-06-08', 1.0, 'worker-1', '11111111-1111-4111-8111-111111111111'),
                    ('honeygain', 20.0, 'USD', '2026-06-10', 1.0, 'server', '')",
            [],
        )
        .unwrap();
        // Pending (unconfirmed) cash-out dated next UTC day (2026-06-11).
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
             VALUES ('repocket', 15.0, 'USD', 1.0, 0, 'paypal', '2026-06-11 00:00:05')",
            [],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    // 1. Before confirming: unconfirmed cash-out must NOT be subtracted.
    let (st, summary) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/summary",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(35.0));
    assert_eq!(summary["paid_out"], json!(0.0));
    assert_eq!(summary["earned_all_time"], json!(35.0));

    let (st, breakdown) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/breakdown",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rp_bd = breakdown
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["platform"] == "repocket")
        .unwrap();
    assert_eq!(rp_bd["balance"], json!(15.0));

    let (st, raw_list) = send_json(app.clone(), Method::GET, "/api/earnings", &token, None).await;
    assert_eq!(st, StatusCode::OK);
    let rp_raw = raw_list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["platform"] == "repocket")
        .unwrap();
    assert_eq!(rp_raw["balance"], json!(15.0));

    let (st, deployed) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/deployed",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rp_dep = deployed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "repocket")
        .unwrap();
    assert_eq!(rp_dep["balance"], json!(15.0));

    let (st, prog) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/repocket/payout-progress",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["current_balance"], json!(15.0));
    assert_eq!(prog["lifetime_earned"], json!(15.0));

    // 2. Confirm the pending cash-out through the real route.
    let (st, _) = send_json(
        app.clone(),
        Method::POST,
        &format!("/api/earnings/payouts/{pending_id}/confirm"),
        &token,
        Some(json!({"method": "paypal"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Every balance reader drops repocket from 15.0 to 0.0 and never double-counts Earned all time.
    let (st, summary) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/summary",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(20.0));
    assert_eq!(summary["paid_out"], json!(15.0));
    assert_eq!(summary["earned_all_time"], json!(35.0));

    let (st, breakdown) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/breakdown",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rp_bd = breakdown
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["platform"] == "repocket")
        .unwrap();
    assert_eq!(rp_bd["balance"], json!(0.0));

    let (st, raw_list) = send_json(app.clone(), Method::GET, "/api/earnings", &token, None).await;
    assert_eq!(st, StatusCode::OK);
    let rp_raw = raw_list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["platform"] == "repocket")
        .unwrap();
    assert_eq!(rp_raw["balance"], json!(0.0));

    let (st, deployed) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/deployed",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rp_dep = deployed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "repocket")
        .unwrap();
    assert_eq!(rp_dep["balance"], json!(0.0));

    let (st, prog) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/repocket/payout-progress",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["current_balance"], json!(0.0));
    assert_eq!(prog["lifetime_earned"], json!(15.0));

    // Metrics reflect the adjusted balance too (fresh scrape).
    let (st, metrics_body) = send_text(app.clone(), "/metrics", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        metrics_body
            .contains("cashpilot_earnings_balance{currency=\"USD\",platform=\"repocket\"} 0.0\n"),
        "expected repocket balance metric to be 0.0, got:\n{metrics_body}"
    );
    assert!(
        metrics_body.contains("cashpilot_earnings_total_usd 20.0\n"),
        "expected total usd metric to be 20.0, got:\n{metrics_body}"
    );

    // Stored history is unchanged.
    let (st, history) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/history?period=all",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["platform"] == "repocket"
                && r["date"] == "2026-06-10"
                && r["balance"] == json!(9.0))
            && history
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["platform"] == "repocket"
                    && r["date"] == "2026-06-08"
                    && r["balance"] == json!(6.0)),
        "stored history must remain unchanged: {history}"
    );

    // 3. Undo the confirmed cash-out through the real route: old numbers come back by themselves.
    let (st, _) = send_json(
        app.clone(),
        Method::DELETE,
        &format!("/api/earnings/payouts/{pending_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, summary) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/summary",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(35.0));
    assert_eq!(summary["paid_out"], json!(0.0));
    assert_eq!(summary["earned_all_time"], json!(35.0));

    let (st, deployed) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/deployed",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rp_dep = deployed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "repocket")
        .unwrap();
    assert_eq!(rp_dep["balance"], json!(15.0));

    let (st, prog) = send_json(
        app.clone(),
        Method::GET,
        "/api/services/repocket/payout-progress",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["current_balance"], json!(15.0));
    assert_eq!(prog["lifetime_earned"], json!(15.0));

    // 4. Same-day cash-out on a discontinued service is NOT subtracted, and a live service cash-out is NOT subtracted.
    let (st, _) = send_json(
        app.clone(),
        Method::POST,
        "/api/earnings/payouts",
        &token,
        Some(json!({
            "platform": "repocket",
            "amount": 5.0,
            "currency": "USD",
            "date": "2026-06-10"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(
        app.clone(),
        Method::POST,
        "/api/earnings/payouts",
        &token,
        Some(json!({
            "platform": "honeygain",
            "amount": 8.0,
            "currency": "USD",
            "date": "2026-06-11"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, summary) = send_json(app, Method::GET, "/api/earnings/summary", &token, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(35.0));
    assert_eq!(summary["paid_out"], json!(13.0));
    assert_eq!(summary["earned_all_time"], json!(48.0));
}

fn build_live_app_with_rates(
    dir: &std::path::Path,
    fixed_now: Option<chrono::DateTime<Utc>>,
    rates: cashpilot_server_jobs::LiveRates,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
    );
    let owner_token = "owner-fixture-token-1234567890";
    let routers = build_routers_with_live_state(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("signing-key-fixture-0123456789abcdef0123456789abcdef"),
            bearer: BearerKeys {
                admin: Some(Secret::new(owner_token)),
                readonly: Some(Secret::new("readonly-fixture-token-1234567890")),
                fleet: Some(Secret::new("fleet-fixture-token-123456")),
                metrics: None,
            },
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            session_epoch: 0.0,
            metrics_enabled: true,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: Some(rates),
            fixed_now,
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap();
    (store, jobs, routers.ui, owner_token.to_owned())
}

#[tokio::test]
async fn discontinued_old_reading_60d_adjusts_payout_progress() {
    let dir = tempfile::tempdir().unwrap();
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('rp-srv', 'repocket', 'server', '', 0)",
            [],
        )
        .unwrap();
        // Last reading is 66 days before fixed_now (well past 30-day window).
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
             VALUES ('repocket', 15.0, 'USD', '2026-04-20', 1.0, 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
             VALUES ('repocket', 15.0, 'USD', 1.0, 1, 'paypal', '2026-06-20 10:00:00')",
            [],
        )
        .unwrap();
    });

    let (st, prog) = send_json(
        app,
        Method::GET,
        "/api/services/repocket/payout-progress",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["current_balance"], json!(0.0));
    assert_eq!(prog["lifetime_earned"], json!(15.0));
}

#[tokio::test]
async fn discontinued_two_currencies_allocates_once_across_all_readers() {
    let dir = tempfile::tempdir().unwrap();
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();
    let rates = cashpilot_server_jobs::LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: [("EUR".to_owned(), 0.8)].into(),
        crypto_usd: Default::default(),
    });
    let (store, _jobs, app, token) = build_live_app_with_rates(dir.path(), Some(fixed_now), rates);

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('rp-0', 'repocket', 'server', '', 0),
                    ('rp-1', 'repocket', 'worker-1', '11111111-1111-4111-8111-111111111111', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
             VALUES ('repocket', 10.0, 'USD', '2026-06-10', 1.0, 'server', ''),
                    ('repocket', 10.0, 'EUR', '2026-06-10', 1.25, 'worker-1', '11111111-1111-4111-8111-111111111111')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
             VALUES ('repocket', 10.0, 'USD', 1.0, 1, '', '2026-06-20 10:00:00')",
            [],
        )
        .unwrap();
    });

    let (st, summary) = send_json(
        app.clone(),
        Method::GET,
        "/api/earnings/summary",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(12.5));
    assert_eq!(summary["paid_out"], json!(10.0));
    assert_eq!(summary["earned_all_time"], json!(22.5));

    let (st, list) = send_json(app.clone(), Method::GET, "/api/earnings", &token, None).await;
    assert_eq!(st, StatusCode::OK);
    let rows = list.as_array().unwrap();
    let eur = rows
        .iter()
        .find(|r| r["platform"] == "repocket" && r["currency"] == "EUR")
        .unwrap();
    let usd = rows
        .iter()
        .find(|r| r["platform"] == "repocket" && r["currency"] == "USD")
        .unwrap();
    assert_eq!(eur["balance"], json!(10.0));
    assert_eq!(usd["balance"], json!(0.0));

    let (st, metrics) = send_text(app, "/metrics", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        metrics
            .contains("cashpilot_earnings_balance{currency=\"EUR\",platform=\"repocket\"} 10.0\n")
    );
    assert!(
        metrics
            .contains("cashpilot_earnings_balance{currency=\"USD\",platform=\"repocket\"} 0.0\n")
    );
    assert!(metrics.contains("cashpilot_earnings_total_usd 12.5\n"));
}

#[tokio::test]
async fn discontinued_float_leftover_snaps_to_zero() {
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();

    // Float leftover 0.1 + 0.2 - 0.3 snaps to exact 0.0 across all readers.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')", []).unwrap();
            conn.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES ('rp-0', 'repocket', 'server', '', 0),
                        ('rp-1', 'repocket', 'worker-1', '11111111-1111-4111-8111-111111111111', 0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
                 VALUES ('repocket', 0.1, 'USD', '2026-06-10', 1.0, 'server', ''),
                        ('repocket', 0.2, 'USD', '2026-06-10', 1.0, 'worker-1', '11111111-1111-4111-8111-111111111111')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
                 VALUES ('repocket', 0.3, 'USD', 1.0, 1, '', '2026-06-20 10:00:00')",
                [],
            )
            .unwrap();
        });
        let (_, list) = send_json(app.clone(), Method::GET, "/api/earnings", &token, None).await;
        assert_eq!(list[0]["balance"], json!(0.0));
        let (_, deployed) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/deployed",
            &token,
            None,
        )
        .await;
        assert_eq!(deployed[0]["balance"], json!(0.0));
        let (_, metrics) = send_text(app, "/metrics", &token).await;
        assert!(
            metrics.contains(
                "cashpilot_earnings_balance{currency=\"USD\",platform=\"repocket\"} 0.0\n"
            )
        );
    }
}

#[tokio::test]
async fn discontinued_negative_balance_stays_unchanged() {
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();

    // Negative balance on dead service with no cash-out stays -2.0 everywhere.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')", []).unwrap();
            conn.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES ('rp-0', 'repocket', 'server', '', 0),
                        ('hg-0', 'honeygain', 'server', '', 0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
                 VALUES ('repocket', -2.0, 'USD', '2026-06-10', 1.0, 'server', ''),
                        ('honeygain', 20.0, 'USD', '2026-06-10', 1.0, 'server', '')",
                [],
            )
            .unwrap();
        });
        let (_, summary) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/summary",
            &token,
            None,
        )
        .await;
        assert_eq!(summary["total"], json!(18.0));
        let (_, deployed) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/deployed",
            &token,
            None,
        )
        .await;
        let rp = deployed
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "repocket")
            .unwrap();
        assert_eq!(rp["balance"], json!(-2.0));

        // Even with a later confirmed cash-out, a negative balance is not clamped to 0.
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
                 VALUES ('repocket', 10.0, 'USD', 1.0, 1, '', '2026-06-20 10:00:00')",
                [],
            )
            .unwrap();
        });
        let (_, summary_after) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/summary",
            &token,
            None,
        )
        .await;
        assert_eq!(summary_after["total"], json!(18.0));
        let (_, deployed_after) =
            send_json(app, Method::GET, "/api/services/deployed", &token, None).await;
        let rp_after = deployed_after
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "repocket")
            .unwrap();
        assert_eq!(rp_after["balance"], json!(-2.0));
    }
}

#[tokio::test]
async fn discontinued_recorded_rate_wins_over_live_rate() {
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();

    // Recorded rate (0.02) wins over live rate (0.01) across ALL readers.
    {
        let dir = tempfile::tempdir().unwrap();
        let rates = cashpilot_server_jobs::LiveRates::from_rates(cashpilot_pricing::Rates {
            fiat: Default::default(),
            crypto_usd: [("PRE".to_owned(), 0.01)].into(),
        });
        let (store, _jobs, app, token) =
            build_live_app_with_rates(dir.path(), Some(fixed_now), rates);
        store.with_connection(|conn| {
            conn.execute("INSERT INTO deployments (slug, container_id, status) VALUES ('presearch', '', 'external')", []).unwrap();
            conn.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES ('pre-0', 'presearch', 'server', '', 0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
                 VALUES ('presearch', 100.0, 'PRE', '2026-06-10', 0.02, 'server', '')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
                 VALUES ('presearch', 1.0, 'USD', 1.0, 1, '', '2026-06-20 10:00:00')",
                [],
            )
            .unwrap();
        });
        let (_, breakdown) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/breakdown",
            &token,
            None,
        )
        .await;
        assert_eq!(breakdown[0]["balance"], json!(50.0));
        let (_, list) = send_json(app.clone(), Method::GET, "/api/earnings", &token, None).await;
        assert_eq!(list[0]["balance"], json!(50.0));
        let (_, deployed) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/deployed",
            &token,
            None,
        )
        .await;
        assert_eq!(deployed[0]["balance"], json!(50.0));
        let (_, prog) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/presearch/payout-progress",
            &token,
            None,
        )
        .await;
        assert_eq!(prog["current_balance"], json!(50.0));
        let (_, metrics) = send_text(app, "/metrics", &token).await;
        assert!(metrics.contains(
            "cashpilot_earnings_balance{currency=\"PRE\",platform=\"presearch\"} 50.0\n"
        ));
    }
}

#[tokio::test]
async fn discontinued_readers_agree_on_retired_accounts_nodes_unpriced_and_errors() {
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();

    // Other-currency cash-out does not drop lifetime_earned on payout-progress.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('rp-0', 'repocket', 'server', '', 0)", []).unwrap();
            conn.execute("INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) VALUES ('repocket', 15.0, 'USD', '2026-06-10', 1.0, 'server', '')", []).unwrap();
            conn.execute("INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) VALUES ('repocket', 0.0001, 'BTC', 60000.0, 1, '', '2026-06-20 10:00:00')", []).unwrap();
        });
        let (_, prog) = send_json(
            app,
            Method::GET,
            "/api/services/repocket/payout-progress",
            &token,
            None,
        )
        .await;
        assert_eq!(prog["current_balance"], json!(9.0));
        assert_eq!(prog["lifetime_earned"], json!(15.0));
    }

    // Cash-out on a retired account's newer date does not subtract from active account.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')", []).unwrap();
            conn.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES ('rp-1', 'repocket', 'worker-1', '11111111-1111-4111-8111-111111111111', 0),
                        ('rp-2', 'repocket', 'server', '22222222-2222-4222-8222-222222222222', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
                 VALUES ('repocket', 9.0, 'USD', '2026-06-08', 1.0, 'worker-1', '11111111-1111-4111-8111-111111111111'),
                        ('repocket', 1.0, 'USD', '2026-06-12', 1.0, 'server', '22222222-2222-4222-8222-222222222222')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
                 VALUES ('repocket', 7.0, 'USD', 1.0, 1, '', '2026-06-12 10:00:00')",
                [],
            )
            .unwrap();
        });
        let (_, summary) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/summary",
            &token,
            None,
        )
        .await;
        assert_eq!(summary["total"], json!(9.0));
        let (_, deployed) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/deployed",
            &token,
            None,
        )
        .await;
        assert_eq!(deployed[0]["balance"], json!(9.0));
        let (_, prog) = send_json(
            app,
            Method::GET,
            "/api/services/repocket/payout-progress",
            &token,
            None,
        )
        .await;
        assert_eq!(prog["current_balance"], json!(9.0));
    }

    // The node_earnings guard applies uniformly including payout-progress.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', '', 'external')", []).unwrap();
            conn.execute("INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('rp-0', 'repocket', 'server', '', 0)", []).unwrap();
            conn.execute("INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) VALUES ('repocket', 15.0, 'USD', '2026-06-10', 1.0, 'server', '')", []).unwrap();
            conn.execute("INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency) VALUES ('repocket', 'n1', 15.0, 20.0, 0.0, 'USD')", []).unwrap();
            conn.execute("INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) VALUES ('repocket', 15.0, 'USD', 1.0, 1, '', '2026-06-20 10:00:00')", []).unwrap();
        });
        let (_, summary) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/summary",
            &token,
            None,
        )
        .await;
        assert_eq!(summary["total"], json!(15.0));
        let (_, deployed) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/deployed",
            &token,
            None,
        )
        .await;
        assert_eq!(deployed[0]["balance"], json!(15.0));
        let (_, prog) = send_json(
            app,
            Method::GET,
            "/api/services/repocket/payout-progress",
            &token,
            None,
        )
        .await;
        assert_eq!(prog["current_balance"], json!(15.0));
    }

    // Eligibility, and unpriced_platforms cleared after full same-currency cash-out.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('rp-0', 'repocket', 'server', '', 0)", []).unwrap();
            conn.execute("INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) VALUES ('repocket', 100.0, 'ZZZ', '2026-06-10', NULL, 'server', '')", []).unwrap();
        });
        let (_, svc_before) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/repocket",
            &token,
            None,
        )
        .await;
        assert_eq!(svc_before["in_use"], json!(true));
        let (_, sum_before) = send_json(
            app.clone(),
            Method::GET,
            "/api/earnings/summary",
            &token,
            None,
        )
        .await;
        assert_eq!(sum_before["unpriced_platforms"], json!(["repocket"]));

        store.with_connection(|conn| {
            conn.execute("INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) VALUES ('repocket', 100.0, 'ZZZ', NULL, 1, '', '2026-06-20 10:00:00')", []).unwrap();
        });
        let (_, svc_after) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/repocket",
            &token,
            None,
        )
        .await;
        assert_eq!(svc_after["in_use"], json!(false));
        let (_, sum_after) =
            send_json(app, Method::GET, "/api/earnings/summary", &token, None).await;
        assert_eq!(sum_after["unpriced_platforms"], json!([]));
    }

    // SQLite error reading payouts propagates as 500 rather than hiding behind old balance.
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, _jobs, app, token) = build_live_app(dir.path(), Some(fixed_now));
        store.with_connection(|conn| {
            conn.execute("INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('rp-0', 'repocket', 'server', '', 0)", []).unwrap();
            conn.execute("INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) VALUES ('repocket', 15.0, 'USD', '2026-06-10', 1.0, 'server', '')", []).unwrap();
            conn.execute("DROP TABLE payouts", []).unwrap();
        });
        let (st, _) = send_json(app, Method::GET, "/api/earnings", &token, None).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[tokio::test]
async fn discontinued_service_detail_uses_live_rates_for_unpriced_holdings() {
    let dir = tempfile::tempdir().unwrap();
    let rates = cashpilot_server_jobs::LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: [("EUR".to_owned(), 0.8)].into(),
        crypto_usd: Default::default(),
    });
    let (store, _jobs, app, token) = build_live_app_with_rates(dir.path(), None, rates);
    store.with_connection(|db| {
        db.execute_batch(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('rp-0', 'repocket', 'server', '', 0);
             INSERT INTO earnings (platform, balance, currency, date, source, account_id)
             VALUES ('repocket', 8, 'EUR', '2026-06-10', 'server', '');
             INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at)
             VALUES ('repocket', 10, 'USD', 1, '', '2026-06-11')",
        )
        .unwrap();
    });
    let (status, svc) = send_json(app, Method::GET, "/api/services/repocket", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(svc["in_use"], json!(false));
}

#[tokio::test]
async fn discontinued_service_reads_balances_and_cashouts_in_one_snapshot() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, token) = build_live_app(dir.path(), None);
    let path = dir.path().join(cashpilot_store_server::SERVER_DB_FILENAME);
    store.with_connection(|db| {
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('rp-0', 'repocket', 'server', '', 0);
             INSERT INTO earnings (platform, balance, currency, date, source, account_id)
             VALUES ('repocket', 8, 'USD', '2026-06-10', 'server', '')",
        )
        .unwrap();
        // Commit a payout between reading the holdings and executing the payout query.
        let mut once = Some(path);
        db.authorizer(Some(move |ctx: AuthContext<'_>| {
            if matches!(ctx.action, AuthAction::Read { table_name: "payouts", .. })
                && let Some(path) = once.take()
            {
                rusqlite::Connection::open(path)
                    .unwrap()
                    .execute_batch(
                        "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at)
                         VALUES ('repocket', 8, 'USD', 1, '', '2026-06-11')",
                    )
                    .unwrap();
            }
            Authorization::Allow
        }));
    });
    for expected in [true, false] {
        let (status, svc) = send_json(
            app.clone(),
            Method::GET,
            "/api/services/repocket",
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(svc["in_use"], json!(expected));
    }
}
