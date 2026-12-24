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

fn build_live_app(
    dir: &std::path::Path,
    fixed_now: Option<chrono::DateTime<Utc>>,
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
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap();
    (store, jobs, routers.ui, owner_token.to_owned())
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
