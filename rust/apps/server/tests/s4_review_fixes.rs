//! Regression tests for the 17 findings of the S4 correctness review
//! (plan/review-s4-4652ed9b.md). Each test replays the review's reproduction
//! against the router and checks the stored state, not only the answer. The
//! expected answers come from the 3.x Python app (app/main.py, app/routers/*,
//! app/i18n/en.json); the oracle replay in `f10_*` reads answers recorded from
//! the 3.x app itself (tests/fixtures/s4_validation_oracle.json).
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const READONLY_KEY: &str = "ro-s4-fix-111111";
const ADMIN_KEY: &str = "adm-s4-fix-222222";
const FLEET_KEY: &str = "flt-s4-fix-333333";

/// A heartbeat that lists everything: 3.x `placement.inventory_time` trusts it.
const COMPLETE: &str = r#"{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}"#;
/// 30 s before `now()`: fresh.
const FRESH: &str = "2026-12-15 11:59:30";
/// Long before `now()`: outside every grace period.
const OLD: &str = "2026-01-01 00:00:00";

struct Env {
    image_tick: cashpilot_server_jobs::ImageTick,
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    fleet: Router,
    owner: String,
    writer: String,
    viewer: String,
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn setup(fixed_now: Option<DateTime<Utc>>, rates: Option<LiveRates>, fleet_key: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("StrongPass123!").unwrap();
    store.with_connection(|conn| {
        for (name, role) in [
            ("owner", "owner"),
            ("writer", "writer"),
            ("viewer", "viewer"),
        ] {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES (?1, ?2, ?3)",
                rusqlite::params![name, hash, role],
            )
            .unwrap();
        }
    });
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("s4-fix-secret-0123456789abcdef0123456789"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: fleet_key.then(|| Secret::new(FLEET_KEY)),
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
        rates,
        fixed_now,
    })
    .unwrap();
    let cookie = |uid, name, role| {
        format!(
            "cashpilot_session={}",
            routers.auth.sessions.create_token(uid, name, role)
        )
    };
    Env {
        owner: cookie(1, "owner", Role::Owner),
        writer: cookie(2, "writer", Role::Writer),
        viewer: cookie(3, "viewer", Role::Viewer),
        _dir: dir,
        store,
        app: routers.ui,
        fleet: routers.fleet,
        image_tick: routers.image_tick,
    }
}

fn env() -> Env {
    setup(Some(now()), None, true)
}

#[derive(Clone, Copy)]
enum Who<'a> {
    Anon,
    Cookie(&'a str),
    Bearer(&'a str),
}

struct Reply {
    challenge: Option<String>,
    retry_after: Option<u64>,
    status: StatusCode,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("not JSON: {}", self.text))
    }
}

async fn send_full(
    app: &Router,
    method: &str,
    uri: &str,
    who: Who<'_>,
    body: Option<&[u8]>,
    ctype: Option<&str>,
    extra: &[(&str, &str)],
) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    match who {
        Who::Anon => {}
        Who::Cookie(c) => {
            req = req
                .header(header::COOKIE, c)
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost");
        }
        Who::Bearer(k) => req = req.header(header::AUTHORIZATION, format!("Bearer {k}")),
    }
    if let (Some(_), Some(ct)) = (body, ctype) {
        req = req.header(header::CONTENT_TYPE, ct);
    }
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let req = req
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_vec())))
        .unwrap();
    // Independent fixture databases reuse the same slugs, but deploy locks are
    // process-wide. Serialize only their forget requests. The contention tests
    // below acquire the actual locks directly and run independently.
    static FORGET: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let resp = {
        let _guard = if method == "DELETE" && uri.starts_with("/api/deployments/") {
            Some(FORGET.lock().await)
        } else {
            None
        };
        app.clone().oneshot(req).await.unwrap()
    };
    let status = resp.status();
    let challenge = resp
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .map(|v| v.to_str().unwrap().to_owned());
    let retry_after = resp
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().parse().unwrap());
    assert!(!resp.headers().contains_key("x-cashpilot-body-parse-reject"));
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    Reply {
        challenge,
        retry_after,
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

async fn send(app: &Router, method: &str, uri: &str, who: Who<'_>, body: Option<Value>) -> Reply {
    let raw = body.map(|b| b.to_string());
    send_full(
        app,
        method,
        uri,
        who,
        raw.as_deref().map(str::as_bytes),
        Some("application/json"),
        &[],
    )
    .await
}

fn exec(store: &ServerStore, sql: &str) {
    store.with_connection(|conn| conn.execute_batch(sql).unwrap());
}

fn count(store: &ServerStore, sql: &str) -> i64 {
    store.with_connection(|conn| conn.query_row(sql, [], |r| r.get(0)).unwrap())
}

fn text(store: &ServerStore, sql: &str) -> Option<String> {
    store.with_connection(|conn| conn.query_row(sql, [], |r| r.get(0)).unwrap())
}

fn worker(
    store: &ServerStore,
    name: &str,
    status: &str,
    heartbeat: &str,
    containers: &str,
    info: &str,
) -> i64 {
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, client_id, url, status, key_confirmed, containers, system_info, last_heartbeat) \
             VALUES (?1, ?2, 'http://10.0.0.5:8081', ?3, 1, ?4, ?5, ?6)",
            rusqlite::params![name, format!("cid-{name}"), status, containers, info, heartbeat],
        )
        .unwrap();
        conn.last_insert_rowid()
    })
}

fn detail(d: &str) -> Value {
    json!({ "detail": d })
}

// ---------------------------------------------------------------- finding 1

/// A malformed offline inventory is a per-row read failure in 3.x. Every read
/// route must keep serving the rest of the answer instead of turning it into a
/// whole-request 500.
#[tokio::test]
async fn r00_read_routes_skip_one_corrupt_worker_row() {
    let e = env();
    worker(&e.store, "Corrupt", "offline", OLD, "[", COMPLETE);
    worker(
        &e.store,
        "CorruptInfo",
        "offline",
        OLD,
        r#"[{"slug":"storj"}]"#,
        "{",
    );
    for (method, path, who) in [
        ("GET", "/api/fleet/summary", Who::Bearer(READONLY_KEY)),
        ("GET", "/api/earnings/net?days=30", Who::Cookie(&e.owner)),
        ("GET", "/api/collectors/meta", Who::Cookie(&e.owner)),
        ("GET", "/api/image-updates", Who::Cookie(&e.owner)),
    ] {
        let reply = send(&e.app, method, path, who, None).await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "{method} {path}: {}",
            reply.text
        );
        if path == "/api/fleet/summary" {
            let summary = reply.json();
            assert_eq!(summary["total_workers"], 2);
            assert_eq!(summary["unreachable_containers"], 1);
        }
    }
}

const NO_CHECK: &str = "CashPilot Club could not check whether every recorded deployment still runs. Reload the page to try again.";

fn managed(store: &ServerStore, deployed_at: &str, spec: Option<&str>) {
    let blob = spec.map_or_else(String::new, |s| store.fernet().encrypt_value(s).unwrap());
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, spec_encrypted, deployed_at, status) \
             VALUES ('honeygain', '', ?1, ?2, 'running')",
            rusqlite::params![blob, deployed_at],
        )
        .unwrap();
    });
}

fn kept(store: &ServerStore) {
    assert_eq!(
        count(
            store,
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain'"
        ),
        1,
        "the record must stay"
    );
    assert_eq!(
        count(
            store,
            "SELECT COUNT(*) FROM config WHERE key = '_removed_deployment:honeygain'"
        ),
        0
    );
}

#[tokio::test]
async fn f01_forget_refuses_without_proof_of_absence() {
    // A box that cannot read Docker cannot prove absence.
    let e = env();
    managed(&e.store, OLD, None);
    worker(
        &e.store,
        "Box",
        "online",
        FRESH,
        "[]",
        r#"{"docker_available":false}"#,
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail(
            "Box cannot read Docker right now, so CashPilot Club cannot tell whether honeygain runs there."
        )
    );
    kept(&e.store);

    // Running on two boxes inserted Z then A: named in name order.
    let e = env();
    managed(&e.store, OLD, None);
    let running = r#"[{"slug":"honeygain","status":"running"}]"#;
    worker(&e.store, "Z", "online", FRESH, running, COMPLETE);
    let a = worker(&e.store, "A", "online", FRESH, running, COMPLETE);
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail("honeygain still runs on A, Z. Remove it there instead.")
    );
    kept(&e.store);
    let r = send(
        &e.app,
        "DELETE",
        &format!("/api/deployments/honeygain?worker_id={a}"),
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail("honeygain still runs on that box. Remove it there instead.")
    );
    kept(&e.store);

    // An Android app counts as running too.
    let e = env();
    managed(&e.store, OLD, None);
    e.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, client_id, status, apps, system_info, last_heartbeat) \
             VALUES ('Phone', 'cid-phone', 'online', '[{\"slug\":\"honeygain\",\"running\":true}]', \
                     '{\"device_type\":\"android\"}', ?1)",
            [FRESH],
        )
        .unwrap();
    });
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail("honeygain still runs on Phone. Remove it there instead.")
    );
    kept(&e.store);

    // Inside the 30-minute grace period, with a stale heartbeat, or with a
    // partial inventory, absence is not proven.
    for (deployed_at, heartbeat, info) in [
        ("2026-12-15 11:50:00", FRESH, COMPLETE),
        (OLD, "2026-12-15 11:00:00", COMPLETE),
        (OLD, FRESH, r#"{"docker_available":true}"#),
    ] {
        let e = env();
        managed(&e.store, deployed_at, None);
        worker(&e.store, "Box", "online", heartbeat, "[]", info);
        let r = send(
            &e.app,
            "DELETE",
            "/api/deployments/honeygain",
            Who::Cookie(&e.writer),
            None,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::CONFLICT,
            "{deployed_at} {heartbeat} {info}"
        );
        assert_eq!(r.json(), detail(NO_CHECK));
        kept(&e.store);
    }

    // A proxied copy the worker has not confirmed removing.
    let e = env();
    managed(&e.store, OLD, None);
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        &format!(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, removing_since) \
             VALUES (7, {w}, 'honeygain', '2026-12-15 11:00:00')"
        ),
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail(
            "The worker has not confirmed yet. CashPilot Club asks it again with each of its heartbeats and drops the copy once it confirms."
        )
    );
    kept(&e.store);

    // A registered copy on the proxy its spec routes through.
    let e = env();
    managed(&e.store, OLD, Some(r#"{"route":{"proxy_id":7}}"#));
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        &format!(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (7, {w}, 'honeygain')"
        ),
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail("Remove the copies running through this proxy first")
    );
    kept(&e.store);
}

// ---------------------------------------------------------------- finding 2

#[tokio::test]
async fn f02_forget_retires_identities_and_records_the_removal() {
    let e = env();
    managed(&e.store, OLD, None);
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    let enc = e.store.fernet().encrypt_value("device-1").unwrap();
    e.store.with_connection(|conn| {
        for kind in ["env", "backup"] {
            conn.execute(
                "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted) \
                 VALUES ('honeygain', ?1, '1', ?2, 'DEVICE', ?3)",
                rusqlite::params![w, kind, enc],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO alerts (kind, subject, message) VALUES ('missing', 'honeygain', 'gone')",
            [],
        )
        .unwrap();
    });
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json(), json!({ "status": "forgotten" }));
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployments"), 0);
    assert_eq!(
        text(
            &e.store,
            "SELECT status FROM device_identities WHERE kind = 'env'"
        )
        .as_deref(),
        Some("retired")
    );
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM device_identities WHERE kind = 'env' AND retired_at IS NOT NULL"
        ),
        1
    );
    assert_eq!(
        text(
            &e.store,
            "SELECT status FROM device_identities WHERE kind = 'backup'"
        )
        .as_deref(),
        Some("active"),
        "backup identities are never retired"
    );
    assert!(
        e.store
            .get_config("_removed_deployment:honeygain")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM alerts WHERE kind = 'missing'"
        ),
        0
    );

    // An identifier the deploy spec carried is kept in the ledger as retired.
    let e = env();
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    let spec = e
        .store
        .fernet()
        .encrypt_value(r#"{"env":{"EARNAPP_UUID":"sdk-node-0123"}}"#)
        .unwrap();
    e.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
             VALUES ('earnapp', ?1, ?2, ?3)",
            rusqlite::params![w, spec, OLD],
        )
        .unwrap();
    });
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/earnapp",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployment_specs"), 0);
    let (name, status, blob): (String, String, String) = e.store.with_connection(|conn| {
        conn.query_row(
            "SELECT name, status, value_encrypted FROM device_identities WHERE slug = 'earnapp'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    });
    assert_eq!(
        (name.as_str(), status.as_str()),
        ("EARNAPP_UUID", "retired")
    );
    assert_eq!(
        e.store.fernet().decrypt_value(&blob).unwrap(),
        "sdk-node-0123"
    );
    assert!(
        e.store
            .get_config("_removed_deployment:earnapp")
            .unwrap()
            .is_some()
    );
}

// ---------------------------------------------------------------- finding 3

#[tokio::test]
async fn f03_backup_confirm_records_the_reported_state() {
    let e = env();
    let w1 = worker(
        &e.store,
        "Disk",
        "online",
        FRESH,
        r#"[{"slug":"storj","status":"running","state_id":"disk-a"}]"#,
        COMPLETE,
    );
    let w2 = worker(
        &e.store,
        "Gone",
        "online",
        FRESH,
        r#"[{"slug":"storj","status":"missing","state_id":"disk-b"}]"#,
        COMPLETE,
    );
    let url = "/api/payout-registry/storj/backup-confirm";
    let r = send(
        &e.app,
        "POST",
        url,
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": w1 })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        text(
            &e.store,
            &format!("SELECT state_id FROM state_backups WHERE worker_id = {w1}")
        )
        .as_deref(),
        Some("disk-a")
    );

    let r = send(
        &e.app,
        "POST",
        url,
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": w2 })),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json(), detail("That box does not run this service."));
    assert_eq!(
        count(
            &e.store,
            &format!("SELECT COUNT(*) FROM state_backups WHERE worker_id = {w2}")
        ),
        0
    );

    let r = send(
        &e.app,
        "POST",
        "/api/payout-registry/honeygain/backup-confirm",
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": w1 })),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        r.json(),
        detail("This service keeps no irreplaceable state to back up.")
    );

    let r = send(&e.app, "POST", url, Who::Cookie(&e.owner), Some(json!([]))).await;
    assert_eq!(
        (r.status, r.json()),
        (StatusCode::BAD_REQUEST, detail("Expected a JSON object."))
    );
    let r = send(&e.app, "POST", url, Who::Cookie(&e.owner), Some(json!({}))).await;
    assert_eq!(
        (r.status, r.json()),
        (
            StatusCode::BAD_REQUEST,
            detail("worker_id must be a number.")
        )
    );
    let r = send(&e.app, "DELETE", url, Who::Cookie(&e.owner), None).await;
    assert_eq!(
        (r.status, r.json()),
        (
            StatusCode::BAD_REQUEST,
            detail("worker_id must be a number.")
        )
    );

    // Python's int() strips the padding.
    let r = send(
        &e.app,
        "DELETE",
        &format!("{url}?worker_id=%20{w1}%20"),
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM state_backups"), 0);
}

// ---------------------------------------------------------------- finding 4

#[tokio::test]
async fn f04_income_csv_never_prices_history_at_one_live_quote() {
    let rates = LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: [("EUR".to_owned(), 0.95)].into(),
        crypto_usd: Default::default(),
    });
    assert_export_without_provider(setup(Some(now()), Some(rates), true)).await;
}

#[tokio::test]
async fn unconfigured_router_refuses_non_usd_history_without_audit() {
    assert_export_without_provider(env()).await;
}

async fn assert_export_without_provider(e: Env) {
    exec(
        &e.store,
        "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) \
         VALUES ('honeygain', 10.0, 'USD', '2026-11-01', 1.0, 'server', ''), \
                ('honeygain', 14.5, 'USD', '2026-11-10', 1.0, 'server', ''); \
         INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) \
         VALUES ('honeygain', 20.0, 'USD', 1.0, 1, 'paypal', '2026-11-11 08:00:00');",
    );
    let r = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency=EUR",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    // No daily-rates provider: 3.x answers 502 and writes no audit row.
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text);
    assert_eq!(
        r.json(),
        detail("Could not get the daily exchange rates. Try again or export in USD.")
    );
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'income_export'"
        ),
        0
    );
}

// ---------------------------------------------------------------- finding 5

async fn net_case(containers: &str, info: &str, currency: &str) -> Value {
    let rates = LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: [("EUR".to_owned(), 0.9)].into(),
        crypto_usd: Default::default(),
    });
    let e = setup(Some(now()), Some(rates), true);
    e.store.set_config("power_price_per_kwh", "0.20").unwrap();
    e.store.set_config("power_currency", currency).unwrap();
    worker(&e.store, "home-box", "online", FRESH, containers, info);
    exec(
        &e.store,
        "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) \
         VALUES ('honeygain', 10.0, 'USD', '2026-12-05', 1.0, 'server', ''), \
                ('honeygain', 14.5, 'USD', '2026-12-13', 1.0, 'server', '');",
    );
    let r = send(
        &e.app,
        "GET",
        "/api/earnings/net?days=30",
        Who::Cookie(&e.viewer),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()
}

fn close(v: &Value, want: f64) {
    let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
    assert!((got - want).abs() < 1e-9, "got {got}, want {want}");
}

#[tokio::test]
async fn f05_net_power_inputs_match_3x() {
    // Values recorded from 3.x (s4-fix-oracle/o5_net.py).
    let no_cpu = net_case(
        r#"[{"slug":"honeygain","status":"running"}]"#,
        r#"{"docker_available":true,"host_tdp_watts":65.0}"#,
        "USD",
    )
    .await;
    close(&no_cpu["services"][0]["watts"], 26.0);
    close(&no_cpu["total_cost"], 3.744);
    assert_eq!(no_cpu["services"][0]["unmetered"], false);

    let vps = net_case(
        r#"[{"slug":"honeygain","status":"running","cpu_percent":5.0}]"#,
        r#"{"docker_available":true,"hosting_type":"vps","host_tdp_watts":65.0}"#,
        "USD",
    )
    .await;
    close(&vps["services"][0]["watts"], 27.95);
    close(&vps["total_cost"], 4.0248);
    assert_eq!(vps["services"][0]["unmetered"], false);

    let euro = net_case(
        r#"[{"slug":"honeygain","status":"running","cpu_percent":5.0}]"#,
        r#"{"docker_available":true,"host_tdp_watts":65.0}"#,
        "€",
    )
    .await;
    assert_eq!(euro["cost_known"], true, "{euro}");
    close(&euro["total_cost"], 4.472);
}

// ---------------------------------------------------------------- finding 6

#[tokio::test]
async fn f06_tax_reminder_uses_the_owner_day() {
    let at = DateTime::parse_from_rfc3339("2027-01-01T00:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let e = setup(Some(at), None, true);
    exec(
        &e.store,
        "INSERT INTO user_preferences (user_id, timezone) VALUES (1, 'America/New_York')",
    );
    let r = send(
        &e.app,
        "POST",
        "/api/reminders/tax-export/done",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json(), json!({ "done_on": "2026-12-31" }));
    assert_eq!(
        e.store
            .get_config("tax_export_reminder_done")
            .unwrap()
            .as_deref(),
        Some("2026-12-31")
    );
    assert_eq!(
        text(
            &e.store,
            "SELECT detail FROM audit_events WHERE action = 'tax_reminder_done'"
        )
        .as_deref(),
        Some("2026-12-31")
    );
}

// ---------------------------------------------------------------- finding 8

fn enroll_body() -> Value {
    json!({
        "name": "box-1",
        "ui_url": "http://192.168.1.10:8080",
        "address": "192.168.1.20",
        "hostname": "",
        "upgrade_mode": "announce",
    })
}

#[tokio::test]
async fn f08_enrollment_modes_texts_and_limit() {
    let e = env();
    let url = "/api/fleet/enrollment-tokens";
    let tokens = |e: &Env| count(&e.store, "SELECT COUNT(*) FROM enrollment_tokens");
    let audits = |e: &Env| {
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'enroll_token_create'",
        )
    };

    let mut body = enroll_body();
    body["upgrade_mode"] = json!("off");
    let r = send(&e.app, "POST", url, Who::Cookie(&e.owner), Some(body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        r.json(),
        detail("The update mode must be announce or managed.")
    );
    assert_eq!((tokens(&e), audits(&e)), (0, 0));

    for (field, bad, message) in [
        (
            "name",
            "bad name!",
            "Use 1 to 64 Latin letters (A–Z), digits, dots, hyphens or underscores for the name.",
        ),
        (
            "ui_url",
            "ftp://x",
            "Enter the dashboard address as http:// or https://, then the host and an optional port, with no path. Plain http works only with a private address. Localhost is refused, because on the new server it means that server.",
        ),
        (
            "address",
            "8.8.8.8",
            "Enter the new server's private IPv4 address (for example 192.168.1.20) or its Tailscale address (100.64.0.0/10).",
        ),
        (
            "hostname",
            "bad host!",
            "Enter a private host name (for example server-b.lan or server-b.example.ts.net), or leave it empty to use the address.",
        ),
    ] {
        let mut body = enroll_body();
        body[field] = json!(bad);
        let r = send(&e.app, "POST", url, Who::Cookie(&e.owner), Some(body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(
            r.json(),
            json!({ "detail": { "field": field, "message": message } })
        );
    }
    assert_eq!((tokens(&e), audits(&e)), (0, 0));

    // 20 live tokens: the 21st is refused with 3.x's text and not stored.
    for i in 0..20 {
        exec(
            &e.store,
            &format!(
                "INSERT INTO enrollment_tokens (token_hash, name, expires_at) \
                 VALUES ('h{i}', 'n{i}', datetime('now', '+1 hour'))"
            ),
        );
    }
    let r = send(
        &e.app,
        "POST",
        url,
        Who::Cookie(&e.owner),
        Some(enroll_body()),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail(
            "There are already 20 unused enrollment tokens. Revoke one or wait for one to expire."
        )
    );
    assert_eq!((tokens(&e), audits(&e)), (20, 0));

    // No fleet key at all.
    let e = setup(Some(now()), None, false);
    let r = send(
        &e.app,
        "POST",
        url,
        Who::Cookie(&e.owner),
        Some(enroll_body()),
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        r.json(),
        detail("Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume")
    );
    assert_eq!(tokens(&e), 0);
}

/// Without a shared key nothing may pass for it, and a server with its own key stays connected.
#[tokio::test]
async fn without_a_fleet_key_only_a_worker_with_its_own_key_is_let_in() {
    const OWN_CID: &str = "0123456789abcdef0123456789abcdef";
    const OWN_KEY: &str = "fixture-own-worker-key";
    let e = setup(None, None, false);
    worker(&e.store, "box", "online", "2026-12-15 11:59:00", "[]", "{}");
    let encrypted = e.store.fernet().encrypt_value(OWN_KEY).unwrap();
    e.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET client_id = ?1, api_key_enc = ?2",
            [OWN_CID, encrypted.as_str()],
        )
        .unwrap()
    });
    let beat = |cid: &str| {
        json!({"name": "box", "client_id": cid, "containers": [], "system_info": {}}).to_string()
    };
    let url = "/api/workers/heartbeat";
    let json_type = Some("application/json");

    let shared = format!("Bearer {FLEET_KEY}");
    for sent in [
        None,
        Some(""),
        Some("Bearer"),
        Some("Bearer "),
        Some("Bearer None"),
        Some("Bearer changeme"),
        Some(shared.as_str()),
    ] {
        let extra: Vec<_> = sent.map(|v| ("authorization", v)).into_iter().collect();
        for app in [&e.app, &e.fleet] {
            for cid in [OWN_CID, "fedcba9876543210fedcba9876543210"] {
                let body = beat(cid);
                let body = Some(body.as_bytes());
                let r = send_full(app, "POST", url, Who::Anon, body, json_type, &extra).await;
                assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{sent:?}");
                assert_eq!(
                    r.json(),
                    detail(
                        "Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume"
                    )
                );
            }
        }
        let r = send_full(&e.app, "GET", "/api/workers", Who::Anon, None, None, &extra).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{sent:?}");
    }
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM workers"), 1);

    for app in [&e.app, &e.fleet] {
        let body = serde_json::from_str(&beat(OWN_CID)).unwrap();
        let r = send(app, "POST", url, Who::Bearer(OWN_KEY), Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }

    // The Fleet page tells the owner that no key is set.
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/api-key",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.json(), json!({"is_set": false, "source": "none"}));
}

// ---------------------------------------------------------------- finding 9

#[tokio::test]
async fn f09_token_list_probe_and_revoke() {
    let e = env();
    for i in 0..51 {
        exec(
            &e.store,
            &format!(
                "INSERT INTO enrollment_tokens (token_hash, name, created_at, expires_at) \
                 VALUES ('h{i}', 'n{i}', datetime('now', '-{} minutes'), datetime('now', '-1 minute'))",
                100 - i
            ),
        );
    }
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let list = r.json();
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 50, "3.x lists the newest 50");
    assert!(list.iter().all(|t| t["id"] != 1), "the oldest is left out");

    // Revoking an expired, unused token works and is audited.
    let r = send(
        &e.app,
        "DELETE",
        "/api/fleet/enrollment-tokens/1",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM enrollment_tokens WHERE id = 1 AND revoked_at IS NOT NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'enroll_token_revoke'"
        ),
        1
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/fleet/enrollment-tokens/1",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(
        r.json(),
        detail(
            "This token has already been used or revoked. To undo an enrollment, remove the server on the fleet page."
        )
    );

    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/2?probe=bad",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.text,
        r#"{"detail":[{"type":"bool_parsing","loc":["query","probe"],"msg":"Input should be a valid boolean, unable to interpret input","input":"bad"}]}"#
    );

    // A confirmed worker would be asked for its status: never answered
    // without that check.
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        &format!(
            "UPDATE enrollment_tokens SET used_at = datetime('now'), client_id = 'cid-Box' WHERE id = 2; \
             UPDATE workers SET key_confirmed = 1 WHERE id = {w};"
        ),
    );
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/2?probe=true",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["worker"]["reachable"], false);
}

// ---------------------------------------------------------------- finding 10

/// Python `==` on parsed JSON: ints and floats compare by value.
fn py_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_equal(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| py_equal(v, w)))
        }
        _ => a == b,
    }
}

#[tokio::test]
async fn f10_validation_matches_the_3x_oracle() {
    // The same state as the oracle: one online box that lists no containers.
    let e = setup(None, None, true);
    exec(
        &e.store,
        "INSERT INTO workers (name, client_id, containers, system_info, status) \
         VALUES ('Box', 'box', '[]', '{\"docker_available\":true}', 'online')",
    );
    // Rust deliberately needs fleet-wide proof for an unplaced record
    // (PLAN.md). Pin zzz to the oracle's incomplete box so the 155 cases
    // still distinguish a request for worker 1 from unrelated worker ids.
    exec(
        &e.store,
        "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES('zzz',1,'{}')",
    );
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/s4_validation_oracle.json")).unwrap();
    let mut failures = Vec::new();
    for case in &cases {
        let who = match case["who"].as_str().unwrap() {
            "anon" => Who::Anon,
            "viewer" => Who::Cookie(&e.viewer),
            "reader" => Who::Bearer(READONLY_KEY),
            _ => Who::Cookie(&e.owner),
        };
        // The oracle stored request bytes as latin-1 text.
        let body: Option<Vec<u8>> = case["body"].as_str().map(|s| {
            s.chars()
                .map(|c| u8::try_from(u32::from(c)).unwrap())
                .collect()
        });
        let r = send_full(
            &e.app,
            case["m"].as_str().unwrap(),
            case["p"].as_str().unwrap(),
            who,
            body.as_deref(),
            case["ctype"].as_str(),
            &[],
        )
        .await;
        let want_status = case["status"].as_u64().unwrap();
        let want = case["resp"].as_str().unwrap();
        let same = u64::from(r.status.as_u16()) == want_status
            && if want_status == 422 {
                r.text == want
            } else {
                match (
                    serde_json::from_str::<Value>(want),
                    serde_json::from_str::<Value>(&r.text),
                ) {
                    (Ok(a), Ok(b)) => py_equal(&a, &b),
                    _ => r.text == want,
                }
            };
        if !same {
            failures.push(format!(
                "{}: want {want_status} {want}\n    got {} {}",
                case["label"], r.status, r.text
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn f10_validation_runs_before_in_handler_guards() {
    let e = env();
    let r = send(&e.app, "GET", "/api/audit?limit=no", Who::Anon, None).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.text,
        r#"{"detail":[{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"no"}]}"#
    );
    let r = send(
        &e.app,
        "PATCH",
        "/api/users/2",
        Who::Cookie(&e.owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.text,
        r#"{"detail":[{"type":"missing","loc":["body","role"],"msg":"Field required","input":{}}]}"#
    );
    assert_eq!(
        text(&e.store, "SELECT role FROM users WHERE id = 2").as_deref(),
        Some("writer")
    );
    // No body at all: 3.x answers every caller, signed in or not, with the
    // missing-body error before any guard (oracle s4-fix-oracle/o6_empty.py).
    for (m, p) in [
        ("POST", "/api/fleet/enrollment-tokens"),
        ("PATCH", "/api/users/1"),
        ("POST", "/api/activity/settings"),
        ("POST", "/api/activity/delete"),
    ] {
        for who in [
            Who::Anon,
            Who::Cookie(&e.viewer),
            Who::Bearer(READONLY_KEY),
            Who::Bearer(FLEET_KEY),
        ] {
            let r = send_full(&e.app, m, p, who, None, None, &[]).await;
            assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{m} {p}");
            assert_eq!(
                r.text,
                r#"{"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}"#,
                "{m} {p}"
            );
        }
    }
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM enrollment_tokens"), 0);
    // Coercible values are accepted as 3.x does.
    worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    let r = send(
        &e.app,
        "POST",
        "/api/activity/settings",
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": "1", "enabled": "yes" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.json(),
        json!({ "worker_id": 1, "enabled": true, "deleted_raw": 0 })
    );
    assert_eq!(
        e.store
            .get_config("worker_cid-Box_activity")
            .unwrap()
            .as_deref(),
        Some("true")
    );
}

// ---------------------------------------------------------------- finding 11

#[tokio::test]
async fn f11_image_settings_validate_and_refresh_the_bell() {
    let e = env();
    // A fresh store holds the 3.x seed (app/database.py:1234); a refused save
    // must leave it as it was.
    let seeded = e.store.get_config("image_updates").unwrap();
    assert!(seeded.is_some());
    let r = send(
        &e.app,
        "PUT",
        "/api/image-updates",
        Who::Cookie(&e.owner),
        Some(json!({ "mode": "auto" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.text,
        r#"{"detail":[{"type":"missing","loc":["body","hour"],"msg":"Field required","input":{"mode":"auto"}}]}"#
    );
    assert_eq!(e.store.get_config("image_updates").unwrap(), seeded);

    let r = send(
        &e.app,
        "PUT",
        "/api/image-updates",
        Who::Cookie(&e.owner),
        Some(json!({ "mode": "auto", "hour": 24, "services": { "honeygain": "sometimes" } })),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let errs = r.json();
    let locs: Vec<&Value> = errs["detail"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["loc"])
        .collect();
    assert_eq!(
        locs,
        [
            &json!(["body", "hour"]),
            &json!(["body", "services", "honeygain"])
        ]
    );
    assert_eq!(e.store.get_config("image_updates").unwrap(), seeded);

    // A saved setting drops cleared/pushed marks that no longer name the
    // newest row of a service on a box.
    exec(
        &e.store,
        "INSERT INTO image_updates (worker_id, slug, result) VALUES (1, 'honeygain', 'held'), (1, 'honeygain', 'held');",
    );
    e.store
        .set_config(
            "image_updates_cleared",
            r#"{"1|honeygain": 1, "9|gone": 3}"#,
        )
        .unwrap();
    e.store
        .set_config("image_updates_pushed", r#"{"1|honeygain": 2}"#)
        .unwrap();
    let r = send(
        &e.app,
        "PUT",
        "/api/image-updates",
        Who::Cookie(&e.owner),
        Some(json!({ "mode": "notify", "hour": 6, "services": { "honeygain": "off" } })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let saved: Value =
        serde_json::from_str(&e.store.get_config("image_updates").unwrap().unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({ "mode": "notify", "hour": 6, "workers": {}, "services": { "honeygain": "off" } })
    );
    assert_eq!(
        e.store
            .get_config("image_updates_cleared")
            .unwrap()
            .as_deref(),
        Some("{}")
    );
    assert_eq!(
        e.store
            .get_config("image_updates_pushed")
            .unwrap()
            .as_deref(),
        Some(r#"{"1|honeygain": 2}"#)
    );
}

// ---------------------------------------------------------------- finding 12

#[tokio::test]
async fn f12_image_targets_and_order() {
    let e = env();
    let z = worker(
        &e.store,
        "Z",
        "online",
        FRESH,
        r#"[{"slug":"honeygain","deployed_by":"external"},{"slug":"earnapp","deployed_by":"worker"},{"slug":"mysvc","deployed_by":"direct"}]"#,
        r#"{"docker_available":true,"features":["image_updates"]}"#,
    );
    worker(
        &e.store,
        "A",
        "online",
        FRESH,
        r#"[{"slug":"traffmonetizer","deployed_by":"worker"}]"#,
        r#"{"device_type":"desktop","features":["image_updates"]}"#,
    );
    let def = e
        .store
        .fernet()
        .encrypt_value(r#"{"name":"My Service"}"#)
        .unwrap();
    e.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO custom_services (slug, definition_encrypted) VALUES ('mysvc', ?1)",
            [def],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO image_updates (worker_id, slug, result) VALUES (?1, 'mysvc', 'updated')",
            [z],
        )
        .unwrap();
    });
    let r = send(
        &e.app,
        "GET",
        "/api/image-updates",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let body = r.json();
    let names: Vec<&str> = body["workers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["A", "Z"]);
    assert_eq!(
        body["services"],
        json!([{ "slug": "earnapp", "name": "EarnApp" }, { "slug": "mysvc", "name": "My Service" }])
    );
    assert_eq!(body["history"][0]["service"], "My Service");
    assert_eq!(body["running"], false);
}

// ---------------------------------------------------------------- finding 13

async fn collector_slugs(e: &Env) -> Vec<String> {
    let r = send(
        &e.app,
        "GET",
        "/api/collectors/meta",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    r.json()
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["slug"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn f13_dead_collectors_are_not_offered() {
    let e = env();
    assert!(!collector_slugs(&e).await.contains(&"iproyal".to_owned()));
    // An offline box's containers do not count.
    worker(
        &e.store,
        "Off",
        "offline",
        OLD,
        r#"[{"slug":"iproyal","status":"running"}]"#,
        COMPLETE,
    );
    assert!(!collector_slugs(&e).await.contains(&"iproyal".to_owned()));
    // An online one's do, and so does a saved setting.
    worker(
        &e.store,
        "On",
        "online",
        FRESH,
        r#"[{"slug":"iproyal","status":"running"}]"#,
        COMPLETE,
    );
    assert!(collector_slugs(&e).await.contains(&"iproyal".to_owned()));
    let e = env();
    e.store
        .set_config("iproyal_email", "me@example.com")
        .unwrap();
    assert!(collector_slugs(&e).await.contains(&"iproyal".to_owned()));
}

// ---------------------------------------------------------------- finding 14

#[tokio::test]
async fn f14_activity_purge_is_atomic() {
    let e = env();
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        &format!(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class) \
             VALUES ({w}, 'c', 1, 'out', 'tcp', '1.1.1.1', 443, 'public'); \
             INSERT INTO activity_samples (worker_id, container, window_end, status) VALUES ({w}, 'c', 1, 'ok'); \
             CREATE TRIGGER refuse_sample_delete BEFORE DELETE ON activity_samples \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;"
        ),
    );
    let r = send(
        &e.app,
        "POST",
        "/api/activity/delete",
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": w })),
    )
    .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM activity_dest_raw"),
        1,
        "the failed purge must roll back the raw rows too"
    );
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM activity_samples"), 1);

    // Switching off writes the flag and deletes only the raw rows.
    let r = send(
        &e.app,
        "POST",
        "/api/activity/settings",
        Who::Cookie(&e.owner),
        Some(json!({ "worker_id": w, "enabled": false })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.json(),
        json!({ "worker_id": w, "enabled": false, "deleted_raw": 1 })
    );
    assert_eq!(
        e.store
            .get_config("worker_cid-Box_activity")
            .unwrap()
            .as_deref(),
        Some("false")
    );
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM activity_dest_raw"), 0);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM activity_samples"), 1);
}

// ---------------------------------------------------------------- finding 15

#[tokio::test]
async fn f15_error_texts_match_en_json() {
    let e = env();
    let r = send(
        &e.app,
        "PATCH",
        "/api/users/2",
        Who::Cookie(&e.owner),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (
            StatusCode::BAD_REQUEST,
            detail("Role must be viewer, writer, or owner")
        )
    );
    for path in [
        "/api/services/absent/disclosure",
        "/api/services/absent/deploy-risk",
    ] {
        let r = send(&e.app, "GET", path, Who::Cookie(&e.viewer), None).await;
        assert_eq!(
            (r.status, r.json()),
            (StatusCode::NOT_FOUND, detail("Unknown service 'absent'"))
        );
    }
    let r = send(
        &e.app,
        "DELETE",
        "/api/import/drafts/absent",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (
            StatusCode::NOT_FOUND,
            detail("Nothing imported for this service.")
        )
    );

    // The request's language, as 3.x `t()` does.
    let r = send_full(
        &e.app,
        "PATCH",
        "/api/users/99",
        Who::Cookie(&e.owner),
        Some(br#"{"role":"viewer"}"#),
        Some("application/json"),
        &[("accept-language", "es")],
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (StatusCode::NOT_FOUND, detail("No se encontró el usuario"))
    );
}

// ---------------------------------------------------------------- finding 16

#[tokio::test]
async fn r12_deferred_guard_preserves_fastapi_body_parse_400() {
    let e = env();
    let huge = format!(r#"{{"worker_id":1,"x":{}}}"#, "1".repeat(4301));
    for who in [Who::Anon, Who::Cookie(&e.viewer), Who::Cookie(&e.owner)] {
        let reply = send_full(
            &e.app,
            "POST",
            "/api/activity/delete",
            who,
            Some(huge.as_bytes()),
            Some("application/json"),
            &[],
        )
        .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            reply.text,
            r#"{"detail":"There was an error parsing the body"}"#
        );
    }
}

#[tokio::test]
async fn r13_fleet_summary_database_failure_has_starlette_body() {
    let e = env();
    exec(&e.store, "ALTER TABLE workers RENAME TO held_workers");
    let reply = send(
        &e.app,
        "GET",
        "/api/fleet/summary",
        Who::Bearer(READONLY_KEY),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reply.text, "Internal Server Error");
}

// ---------------------------------------------------------------- finding 16

#[tokio::test]
async fn f16_shared_middleware_rejections() {
    let e = env();
    let r = send(&e.app, "GET", "/api/users", Who::Bearer(FLEET_KEY), None).await;
    assert_eq!(
        (r.status, r.json()),
        (
            StatusCode::FORBIDDEN,
            detail("The fleet key only enrolls workers")
        )
    );

    let r = send_full(
        &e.app,
        "POST",
        "/api/activity/delete",
        Who::Anon,
        Some(br#"{"worker_id":1}"#),
        Some("application/json"),
        &[
            ("cookie", e.owner.as_str()),
            ("host", "localhost"),
            ("origin", "http://evil.example"),
        ],
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        r.json(),
        json!({
            "detail": "Cross-site request refused",
            "hint": "Behind a reverse proxy, pass the original Host header or send X-Forwarded-Host.",
        })
    );

    // A wrong explicit key does not hide a valid session.
    let r = send_full(
        &e.app,
        "GET",
        "/api/users",
        Who::Cookie(&e.owner),
        None,
        None,
        &[("authorization", "Bearer not-a-key")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

// Re-review of b4963107. Corrupt inputs and failing reads must not become
// authoritative empty results, even if the caller would be allowed to write.
#[tokio::test]
async fn r01_unreadable_inventory_cannot_prove_absence() {
    let e = env();
    worker(&e.store, "B", "online", FRESH, "[]", COMPLETE);
    managed(&e.store, OLD, None);
    for raw in [
        r#"[{"slug":"honeygain","status":"running","aux":1e400}]"#,
        "[",
        "{}",
        "null",
    ] {
        e.store.with_connection(|c| {
            c.execute("UPDATE workers SET containers=?1", [raw])
                .unwrap()
        });
        for url in [
            "/api/deployments/honeygain",
            "/api/deployments/honeygain?worker_id=1",
        ] {
            let r = send(&e.app, "DELETE", url, Who::Cookie(&e.writer), None).await;
            assert_eq!(r.status, 409, "{raw} {url}");
            kept(&e.store);
        }
    }
}

#[tokio::test]
async fn r03_corrupt_worker_blocks_only_fleet_removal() {
    let e = env();
    let target = worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
    managed(&e.store, OLD, None);
    e.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
             VALUES ('honeygain', ?1, '', ?2)",
            rusqlite::params![target, OLD],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (name, client_id, url, status, key_confirmed, containers, apps, system_info, last_heartbeat) \
             VALUES ('Unrelated', 'cid-unrelated', 'http://10.0.0.6:8081', 'offline', 1, '[]', '[', '{', ?1)",
            rusqlite::params![OLD],
        )
        .unwrap();
    });

    worker(&e.store, "BadContainers", "offline", OLD, "[", COMPLETE);
    let whole = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(whole.status, StatusCode::CONFLICT);
    kept(&e.store);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployment_specs"), 1);

    let scoped = send(
        &e.app,
        "DELETE",
        &format!("/api/deployments/honeygain?worker_id={target}"),
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(scoped.status, StatusCode::OK, "{}", scoped.text);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployment_specs"), 0);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployments"), 0);
}

#[tokio::test]
async fn legacy_forget_checks_every_box_even_with_worker_id() {
    let e = env();
    managed(&e.store, OLD, None);
    worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
    worker(&e.store, "Other", "online", FRESH, "[]", COMPLETE);
    let url = "/api/deployments/honeygain?worker_id=1";
    exec(&e.store, "UPDATE workers SET containers='[' WHERE id=2");
    let refused = send(&e.app, "DELETE", url, Who::Cookie(&e.writer), None).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    kept(&e.store);
    exec(&e.store, "UPDATE workers SET containers='[]' WHERE id=2");
    let allowed = send(&e.app, "DELETE", url, Who::Cookie(&e.writer), None).await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.text);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployments"), 0);
}

#[tokio::test]
async fn r02_bad_spec_retains_route_and_identity_source() {
    let e = env();
    worker(&e.store, "B", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        "INSERT INTO proxied_copies(proxy_id,worker_id,slug) VALUES(7,1,'earnapp')",
    );
    let blob = e
        .store
        .fernet()
        .encrypt_value(r#"{"route":{"proxy_id":7},"env":{"EARNAPP_UUID":"id-72"},"aux":1e400}"#)
        .unwrap();
    e.store.with_connection(|c| c.execute("INSERT INTO deployment_specs(slug,worker_id,spec_encrypted,deployed_at) VALUES('earnapp',1,?1,?2)",rusqlite::params![blob,OLD]).unwrap());
    for _ in 0..2 {
        let r = send(
            &e.app,
            "DELETE",
            "/api/deployments/earnapp?worker_id=1",
            Who::Cookie(&e.writer),
            None,
        )
        .await;
        assert_eq!(r.status, 500);
        assert_eq!(
            text(&e.store, "SELECT spec_encrypted FROM deployment_specs").as_ref(),
            Some(&blob)
        );
        assert_eq!(
            count(
                &e.store,
                "SELECT COUNT(*) FROM config WHERE key='_removed_deployment:earnapp'"
            ),
            0
        );
        assert_eq!(count(&e.store, "SELECT COUNT(*) FROM device_identities"), 0);
        exec(&e.store, "DELETE FROM proxied_copies");
    }
    managed(&e.store, OLD, Some("[]"));
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/honeygain",
        Who::Cookie(&e.writer),
        None,
    )
    .await;
    assert_eq!(r.status, 500);
    kept(&e.store);
    exec(&e.store, "UPDATE deployments SET spec_encrypted=''");
    assert_eq!(
        send(
            &e.app,
            "DELETE",
            "/api/deployments/honeygain",
            Who::Cookie(&e.writer),
            None
        )
        .await
        .status,
        200
    );
}

#[tokio::test]
async fn r03_json_integer_limit_precedes_model_filtering() {
    let e = env();
    worker(&e.store, "B", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        "INSERT INTO activity_samples(worker_id,container,window_end,status) VALUES(1,'c',1,'ok')",
    );
    for digits in [4301, 4300] {
        let body = format!(r#"{{"worker_id":1,"extra":[-{}]}}"#, "1".repeat(digits));
        let r = send_full(
            &e.app,
            "POST",
            "/api/activity/delete",
            Who::Cookie(&e.owner),
            Some(body.as_bytes()),
            Some("application/json"),
            &[],
        )
        .await;
        if digits > 4300 {
            assert_eq!(r.status, 400);
            assert_eq!(r.json(), detail("There was an error parsing the body"));
            assert_eq!(count(&e.store, "SELECT COUNT(*) FROM activity_samples"), 1);
        } else {
            assert_eq!(r.json()["deleted"], 1);
        }
    }
}

#[tokio::test]
async fn r04_unconfirm_checks_space_and_all_digits() {
    let e = env();
    let auth = Who::Cookie(&e.owner);
    worker(
        &e.store,
        "B",
        "online",
        FRESH,
        r#"[{"slug":"storj","state_id":"A"}]"#,
        COMPLETE,
    );
    let url = "/api/payout-registry/storj/backup-confirm";
    assert_eq!(
        send(&e.app, "POST", url, auth, Some(json!({"worker_id":1})))
            .await
            .status,
        200
    );
    for raw in ["%1C1".to_owned(), format!("{}1", "0".repeat(4300))] {
        let r = send(
            &e.app,
            "DELETE",
            &format!("{url}?worker_id={raw}"),
            auth,
            None,
        )
        .await;
        assert_eq!(r.status, 400);
        assert_eq!(count(&e.store, "SELECT COUNT(*) FROM state_backups"), 1);
    }
    let good = format!("{url}?worker_id=%09%2B{}_%D9%A1%20", "0".repeat(4299));
    assert_eq!(send(&e.app, "DELETE", &good, auth, None).await.status, 200);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM state_backups"), 0);
}

#[tokio::test]
async fn r05_income_read_failure_never_exports_or_audits() {
    let e = env();
    exec(
        &e.store,
        "INSERT INTO payouts(platform,amount,detected_at,confirmed) VALUES('foo',12,'2026-11-03',1)",
    );
    for sql in [
        "ALTER TABLE payouts RENAME TO held_payouts",
        "ALTER TABLE held_payouts RENAME TO payouts; UPDATE payouts SET amount='invalid'",
        "DELETE FROM payouts; ALTER TABLE earnings RENAME TO held_earnings",
    ] {
        exec(&e.store, sql);
        for currency in ["EUR", "USD"] {
            let url = format!(
                "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency={currency}"
            );
            let r = send(&e.app, "GET", &url, Who::Cookie(&e.owner), None).await;
            assert_eq!(r.status, 500, "{sql} {currency}");
            assert_eq!(
                count(
                    &e.store,
                    "SELECT COUNT(*) FROM audit_events WHERE action='income_export'"
                ),
                0
            );
        }
    }
}

#[tokio::test]
async fn r06_failed_refresh_keeps_both_maps_and_last_run() {
    let e = env();
    let keys = ["image_updates_cleared", "image_updates_pushed"];
    for key in keys {
        e.store.set_config(key, r#"{"1|storj":1}"#).unwrap();
    }
    e.store
        .set_config("image_updates", r#"{"last_run":"yesterday"}"#)
        .unwrap();
    exec(
        &e.store,
        "INSERT INTO image_updates(worker_id,slug,result) VALUES(1,'storj','held'); ALTER TABLE image_updates RENAME TO held_updates",
    );
    let save = || {
        send(
            &e.app,
            "PUT",
            "/api/image-updates",
            Who::Cookie(&e.owner),
            Some(json!({"mode":"notify","hour":3})),
        )
    };
    let r = save().await;
    assert_eq!(r.status, 200);
    let saved: Value =
        serde_json::from_str(&e.store.get_config("image_updates").unwrap().unwrap()).unwrap();
    assert_eq!(saved["hour"], 3);
    assert_eq!(saved["last_run"], "yesterday");
    for key in keys {
        assert_eq!(
            e.store.get_config(key).unwrap().as_deref(),
            Some(r#"{"1|storj":1}"#)
        );
    }
    e.store.set_config("image_updates", "{").unwrap();
    // Malformed settings can be repaired even while the bell is unavailable.
    assert_eq!(save().await.status, 200);
    let repaired: Value =
        serde_json::from_str(&e.store.get_config("image_updates").unwrap().unwrap()).unwrap();
    assert_eq!(repaired["mode"], "notify");
    assert_eq!(repaired["hour"], 3);
    assert!(repaired.get("last_run").is_none());
    for key in keys {
        assert_eq!(
            e.store.get_config(key).unwrap().as_deref(),
            Some(r#"{"1|storj":1}"#)
        );
    }
}

#[tokio::test]
async fn r07_failed_lookup_is_not_a_removed_worker_or_token() {
    let e = env();
    let auth = Who::Cookie(&e.owner);
    worker(&e.store, "B", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        "INSERT INTO enrollment_tokens(token_hash,name,expires_at,used_at,client_id) VALUES('test','b',datetime('now'),datetime('now'),'cid-B'); ALTER TABLE workers RENAME TO held_workers",
    );
    let url = "/api/fleet/enrollment-tokens/1";
    assert_eq!(
        send(&e.app, "GET", &format!("{url}?probe=true"), auth, None)
            .await
            .status,
        500
    );
    exec(
        &e.store,
        "ALTER TABLE enrollment_tokens RENAME TO held_tokens",
    );
    for method in ["GET", "DELETE"] {
        assert_eq!(send(&e.app, method, url, auth, None).await.status, 500);
    }
}

#[tokio::test]
async fn r08_net_rejects_bad_cpu_and_missing_sources() {
    let e = env();
    e.store.set_config("power_price_per_kwh", "0.20").unwrap();
    worker(
        &e.store,
        "B",
        "online",
        FRESH,
        r#"[{"slug":"honeygain","status":"running","cpu_percent":"oops"}]"#,
        COMPLETE,
    );
    exec(
        &e.store,
        "INSERT INTO earnings (platform,balance,currency,date,fx_rate_usd,source,account_id) VALUES ('honeygain',10,'USD','2026-12-05',1,'server',''),('honeygain',14,'USD','2026-12-13',1,'server','')",
    );
    for sql in [
        "SELECT 1",
        "UPDATE workers SET containers='[]'; ALTER TABLE deployments RENAME TO held_deployments",
        "ALTER TABLE held_deployments RENAME TO deployments; ALTER TABLE config RENAME TO held_config",
    ] {
        exec(&e.store, sql);
        let r = send(
            &e.app,
            "GET",
            "/api/earnings/net?days=30",
            Who::Cookie(&e.viewer),
            None,
        )
        .await;
        assert_eq!(r.status, 500, "{sql} {}", r.text);
    }
}

#[tokio::test]
async fn r09_metadata_does_not_omit_failed_reads() {
    let e = env();
    let auth = Who::Cookie(&e.owner);
    worker(
        &e.store,
        "B",
        "online",
        FRESH,
        r#"[{"slug":"iproyal"}]"#,
        COMPLETE,
    );
    for (table, url) in [
        ("workers", "/api/collectors/meta"),
        ("deployments", "/api/collectors/meta"),
        ("config", "/api/collectors/meta"),
        ("import_drafts", "/api/import/drafts"),
        ("custom_services", "/api/image-updates"),
        ("config", "/api/image-updates"),
    ] {
        exec(
            &e.store,
            &format!("ALTER TABLE {table} RENAME TO held_{table}"),
        );
        let r = send(&e.app, "GET", url, auth, None).await;
        assert_eq!(r.status, 500, "{table} {url}");
        if table == "workers" {
            assert_eq!(
                send(
                    &e.app,
                    "POST",
                    "/api/activity/delete",
                    auth,
                    Some(json!({"worker_id":1}))
                )
                .await
                .status,
                500
            );
        }
        exec(
            &e.store,
            &format!("ALTER TABLE held_{table} RENAME TO {table}"),
        );
    }
}

#[tokio::test]
async fn r10_shared_refusals_use_the_request_locale() {
    let e = env();
    for (who, status, message) in [
        (Who::Anon, 401, "No autenticado"),
        (
            Who::Bearer(FLEET_KEY),
            403,
            "La clave de flota solo sirve para dar de alta workers",
        ),
        (
            Who::Cookie(&e.viewer),
            403,
            "Se requiere acceso de propietario",
        ),
    ] {
        let r = send_full(
            &e.app,
            "GET",
            "/api/users",
            who,
            None,
            None,
            &[("accept-language", "es")],
        )
        .await;
        assert_eq!(r.status, status);
        assert_eq!(r.json(), detail(message));
    }
    let cookie = format!("{}; cp-lang=es", e.owner);
    let r = send_full(
        &e.app,
        "POST",
        "/api/activity/delete",
        Who::Anon,
        None,
        None,
        &[
            ("cookie", &cookie),
            ("host", "localhost"),
            ("origin", "http://evil.example"),
            ("accept-language", "en"),
        ],
    )
    .await;
    assert_eq!(r.status, 403);
    assert_eq!(
        r.json(),
        json!({"detail":"Solicitud entre sitios rechazada","hint":"Detrás de un proxy inverso, pasa la cabecera Host original o envía X-Forwarded-Host."})
    );
}

// Status, detail and challenge observed through app.main.app with ASGITransport.
// Exercise the actual router, including /api/audit's deferred guard.
#[tokio::test]
async fn auth_i18n_matches_3x_for_every_caller() {
    let e = env();
    let ok = (200, "", "");
    let anonymous = (401, "Not authenticated", "No autenticado");
    let fleet = (
        403,
        "The fleet key only enrolls workers",
        "La clave de flota solo sirve para dar de alta workers",
    );
    let reader = (403, "Read-only token", "Token de solo lectura");
    let writer = (403, "Insufficient permissions", "Permisos insuficientes");
    let owner = (
        403,
        "Owner access required",
        "Se requiere acceso de propietario",
    );
    let session = (
        403,
        "Sign in to the dashboard as the owner to see device ids",
        "Inicia sesión en el panel como propietario para ver los IDs de dispositivo",
    );
    let register = (
        403,
        "Only owners can add users",
        "Solo los propietarios pueden añadir usuarios",
    );
    // An invalid username reaches form validation for either kind of owner.
    let invalid = (400, "", "");
    let mut differences = Vec::new();
    for (name, who, [read, auth, write, admin, registration, interactive]) in [
        // Reader, Auth, Writer, Owner, registration, OwnerSession
        (
            "anonymous",
            Who::Anon,
            [
                anonymous, anonymous, anonymous, anonymous, register, anonymous,
            ],
        ),
        (
            "owner",
            Who::Cookie(&e.owner),
            [ok, ok, ok, ok, invalid, ok],
        ),
        (
            "writer",
            Who::Cookie(&e.writer),
            [ok, ok, ok, owner, register, owner],
        ),
        (
            "viewer",
            Who::Cookie(&e.viewer),
            [ok, ok, writer, owner, register, owner],
        ),
        (
            "admin",
            Who::Bearer(ADMIN_KEY),
            [ok, ok, ok, ok, invalid, session],
        ),
        (
            "fleet",
            Who::Bearer(FLEET_KEY),
            [fleet, fleet, fleet, fleet, register, fleet],
        ),
        (
            "readonly",
            Who::Bearer(READONLY_KEY),
            [ok, reader, reader, reader, register, reader],
        ),
    ] {
        for (path, (status, en, es)) in [
            ("/api/earnings/summary", read),
            ("/api/mode", auth),
            ("/api/star-prompt", write),
            ("/api/audit", admin),
            ("/register", registration),
            ("/api/restore", interactive),
            ("/api/identities/1/change", interactive),
        ] {
            // These two handlers are still carried on S4. Only compare their denials.
            let (method, body, content_type) = match path {
                "/register" => (
                    "POST",
                    Some("username=x&password=short&password_confirm=short"),
                    Some("application/x-www-form-urlencoded"),
                ),
                "/api/restore" | "/api/identities/1/change" if status == 200 => continue,
                "/api/restore" => (
                    "POST",
                    Some(r#"{"upload_id":"missing"}"#),
                    Some("application/json"),
                ),
                "/api/identities/1/change" => ("POST", Some("{}"), Some("application/json")),
                _ => ("GET", None, None),
            };
            for (source, language, message) in
                [("en", "en", en), ("es", "es", es), ("cookie", "en", es)]
            {
                let mut headers = vec![("accept-language", language)];
                let cookie;
                let caller = match (source, who) {
                    ("cookie", Who::Cookie(c)) => {
                        cookie = format!("{c}; cp-lang=es");
                        Who::Cookie(&cookie)
                    }
                    ("cookie", _) => {
                        headers.push(("cookie", "cp-lang=es"));
                        who
                    }
                    _ => who,
                };
                let r = send_full(
                    &e.app,
                    method,
                    path,
                    caller,
                    body.map(str::as_bytes),
                    content_type,
                    &headers,
                )
                .await;
                let detail = if r.status == 400 && path == "/register" {
                    Value::Null
                } else {
                    r.json()["detail"].clone()
                };
                let case = format!("{source} {name} {path}");
                let actual = json!([r.status.as_u16(), detail, r.challenge]);
                let wanted = json!([
                    status,
                    (!message.is_empty()).then_some(message),
                    (status == 401).then_some("Bearer")
                ]);
                if actual != wanted {
                    differences.push(format!("{case}: {actual} != {wanted}"));
                }
            }
        }
    }
    for (headers, expected) in [
        (vec![], anonymous.1),
        (
            vec![
                ("cookie", "cp-lang=bogus"),
                ("accept-language", "en;q=0.2, es-MX;q=0.8"),
            ],
            anonymous.2,
        ),
    ] {
        let r = send_full(&e.app, "GET", "/api/mode", Who::Anon, None, None, &headers).await;
        assert_eq!(r.status, 401);
        assert_eq!(r.json(), detail(expected));
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[tokio::test]
async fn auth_i18n_login_errors_and_retry_after() {
    let e = env();
    let mut invalid_login = None;
    for attempt in 1..=6 {
        let r = send_full(
            &e.app,
            "POST",
            "/login",
            Who::Anon,
            Some(b"username=nobody&password=wrong"),
            Some("application/x-www-form-urlencoded"),
            &[("cookie", "cp-lang=es"), ("accept-language", "en")],
        )
        .await;
        if attempt == 6 {
            assert_eq!(r.status, 429);
            assert!((241..=300).contains(&r.retry_after.unwrap()));
            assert!(r.text.contains("Demasiados intentos de inicio de sesión. Espera 5 minutos y vuelve a intentarlo."), "{}", r.text);
        } else {
            assert_eq!(r.status, 401);
            assert!(r.challenge.is_none());
            invalid_login = Some(r.text);
        }
    }
    assert!(
        invalid_login
            .unwrap()
            .contains("Nombre de usuario o contraseña no válidos")
    );
}

#[tokio::test]
async fn auth_login_origin_unauthenticated_deviation() {
    let e = env();
    let form = Some("application/x-www-form-urlencoded");
    let r = send_full(
        &e.app,
        "POST",
        "/login",
        Who::Anon,
        Some(b"username=x&password=x"),
        form,
        &[
            ("host", "localhost"),
            ("origin", "http://evil.example"),
            ("accept-language", "es"),
        ],
    )
    .await;
    assert_eq!(r.status, 403);
    assert_eq!(
        r.json(),
        json!({"detail": "Solicitud entre sitios rechazada"})
    );
}

#[tokio::test]
async fn auth_i18n_registration_errors() {
    let e = env();
    let form = Some("application/x-www-form-urlencoded");
    for (name, password, confirmation, message) in [
        (
            "x",
            "short",
            "short",
            "El nombre de usuario debe tener entre 3 y 32 caracteres alfanuméricos (a-z, 0-9, _ -)",
        ),
        ("new", "short", "different", "Las contraseñas no coinciden"),
        (
            "owner",
            "longenough",
            "longenough",
            "Ese nombre de usuario ya está en uso",
        ),
        (
            "new",
            "short",
            "short",
            "La contraseña debe tener al menos 10 caracteres",
        ),
    ] {
        let body = format!("username={name}&password={password}&password_confirm={confirmation}");
        let r = send_full(
            &e.app,
            "POST",
            "/register",
            Who::Cookie(&e.owner),
            Some(body.as_bytes()),
            form,
            &[("accept-language", "es")],
        )
        .await;
        assert_eq!(r.status, 400);
        assert!(r.text.contains(message), "{}", r.text);
    }
}

#[tokio::test]
async fn auth_i18n_first_run_denials() {
    let e = env();
    exec(
        &e.store,
        "DELETE FROM users; DELETE FROM config WHERE key = '_setup_token';",
    );
    // First the network check, then a missing token is rearmed. A second
    // request without the token gets the ordinary first-run refusal.
    for (peer, expected) in [
        (
            "8.8.8.8:5000",
            "La configuración inicial solo se permite desde redes privadas",
        ),
        (
            "127.0.0.1:5000",
            "Se acaba de escribir un token de configuración en el registro del contenedor.",
        ),
        (
            "127.0.0.1:5000",
            "La configuración inicial requiere el token de configuración que aparece en los registros del servidor",
        ),
    ] {
        let req = Request::post("/register")
            .extension(axum::extract::ConnectInfo::<std::net::SocketAddr>(
                peer.parse().unwrap(),
            ))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT_LANGUAGE, "es")
            .body(Body::from("username=x&password=x&password_confirm=x"))
            .unwrap();
        let response = e.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 403);
        let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            detail(expected)
        );
    }
}

#[tokio::test]
async fn auth_i18n_worker_challenge_matches_on_both_listeners() {
    let e = env();
    for app in [&e.app, &e.fleet] {
        let r = send_full(
            app,
            "POST",
            "/api/workers/heartbeat",
            Who::Anon,
            Some(br#"{"name":"phone","url":"","containers":[]}"#),
            Some("application/json"),
            &[("cookie", "cp-lang=es"), ("accept-language", "en")],
        )
        .await;
        assert_eq!(r.status, 401);
        assert_eq!(r.challenge.as_deref(), Some("Bearer"));
        assert_eq!(r.json(), detail("Clave de API no válida"));
    }
}

#[tokio::test]
async fn review_external_forget_requires_complete_fleet() {
    let e = env();
    managed(&e.store, FRESH, None);
    exec(&e.store, "UPDATE deployments SET status='external'");
    worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
    worker(
        &e.store,
        "Other",
        "online",
        FRESH,
        "[]",
        &COMPLETE.replace("\"containers_listed\":true", "\"containers_listed\":false"),
    );
    let url = "/api/deployments/honeygain?worker_id=1";
    let refused = send(&e.app, "DELETE", url, Who::Cookie(&e.writer), None).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.json(), detail(NO_CHECK));
    kept(&e.store);
    exec(
        &e.store,
        "UPDATE workers SET system_info=(SELECT system_info FROM workers WHERE id=1)",
    );
    // The managed deployment grace period does not apply to an external record.
    assert_eq!(
        send(&e.app, "DELETE", url, Who::Cookie(&e.writer), None)
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn review_depth_precedes_auth() {
    let e = env();
    for (method, url, start, end) in [
        ("PATCH", "/api/users/1", "[", "]"),
        ("POST", "/api/activity/delete", r#"{"x":"#, "}"),
    ] {
        let raw = format!("{}0{}", start.repeat(100_000), end.repeat(100_000));
        let r = send_full(
            &e.app,
            method,
            url,
            Who::Anon,
            Some(raw.as_bytes()),
            Some("application/json"),
            &[],
        )
        .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json(), detail("There was an error parsing the body"));
    }
}

#[test]
fn review_login_rechecks_after_verification() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(login_during_demotion());
}

async fn login_during_demotion() {
    let e = env();
    let login = e.app.clone().oneshot(
        Request::post("/login")
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "username=owner&password={pw}",
                pw = "StrongPass123%21"
            )))
            .unwrap(),
    );
    tokio::pin!(login);
    // Suspend login at the bcrypt await. Queue a fence on the single blocking
    // worker so verification has finished before the demotion commits.
    tokio::select! { biased; _ = &mut login => panic!("expected bcrypt await"), () = std::future::ready(()) => {} }
    tokio::task::spawn_blocking(|| {}).await.unwrap();
    exec(&e.store, "UPDATE users SET role='owner' WHERE id=2");
    assert_eq!(
        send(
            &e.app,
            "PATCH",
            "/api/users/1",
            Who::Bearer(ADMIN_KEY),
            Some(json!({"role":"viewer"}))
        )
        .await
        .status,
        200
    );
    let response = login.await.unwrap();
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        send(&e.app, "GET", "/api/users", Who::Cookie(cookie), None)
            .await
            .status,
        403
    );
}

#[tokio::test]
async fn review_self_password_uses_committed_role() {
    let e = env();
    exec(&e.store,"UPDATE users SET role='owner' WHERE id=2;
        CREATE TRIGGER demote AFTER UPDATE OF password ON users BEGIN UPDATE users SET role='viewer' WHERE id=NEW.id; END;");
    let req = Request::post("/api/users/me/password")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, &e.owner)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"current_password":"StrongPass123!","new_password":"ReplacementPass123!"})
                .to_string(),
        ))
        .unwrap();
    let response = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        send(&e.app, "GET", "/api/users", Who::Cookie(cookie), None)
            .await
            .status,
        403
    );
}

#[tokio::test]
async fn review_admin_cannot_delete_sole_owner() {
    let e = env();
    let r = send(
        &e.app,
        "DELETE",
        "/api/users/1",
        Who::Bearer(ADMIN_KEY),
        None,
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json(), detail("Cannot remove the last owner"));
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM users WHERE role='owner'"),
        1
    );
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM session_revocations"),
        0
    );
}

#[tokio::test]
async fn review_demotion_checks_owner_at_write() {
    let e = env();
    // Force the competing demotion at the old gap between the owner count and UPDATE.
    exec(&e.store,"UPDATE users SET role='owner' WHERE id=2;
        CREATE TRIGGER competing AFTER INSERT ON session_revocations BEGIN UPDATE users SET role='viewer' WHERE id=1; END;");
    let r = send(
        &e.app,
        "PATCH",
        "/api/users/2",
        Who::Cookie(&e.owner),
        Some(json!({"role":"writer"})),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json(), detail("Cannot remove the last owner"));
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM users WHERE role='owner'"),
        2
    );
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM session_revocations"),
        0
    );
}

#[tokio::test]
async fn review_bcrypt_yields_to_executor() {
    let e = env();
    for (url, body) in [
        (
            "/api/users/me/password",
            json!({"current_password":"wrong","new_password":"NewPassword123!"}),
        ),
        (
            "/api/users/2/password",
            json!({"new_password":"NewPassword123!"}),
        ),
        (
            "/api/identities/export",
            json!({"step_up_password":"StrongPass123!"}),
        ),
    ] {
        let request = send(&e.app, "POST", url, Who::Cookie(&e.owner), Some(body));
        tokio::pin!(request);
        tokio::select! { biased; _ = &mut request => panic!("bcrypt ran synchronously on {url}"), () = std::future::ready(()) => {} }
        assert_eq!(
            request.await.status,
            if url.contains("/me/") { 403 } else { 200 }
        );
    }
}

#[tokio::test]
async fn review_bad_credential_is_empty() {
    let e = env();
    exec(
        &e.store,
        "INSERT OR REPLACE INTO config(key,value) VALUES ('iproyal_password','enc:bad')",
    );
    assert!(!collector_slugs(&e).await.contains(&"iproyal".to_owned()));
    e.store.set_config("iproyal_email", "present").unwrap();
    assert!(collector_slugs(&e).await.contains(&"iproyal".to_owned()));
}

#[tokio::test]
async fn review_bad_draft_is_skipped() {
    let e = env();
    exec(
        &e.store,
        r#"INSERT INTO import_drafts(slug,source,env_encrypted) VALUES ('bad','test','enc:bad'),('good','test','{"A":"value"}')"#,
    );
    let r = send(
        &e.app,
        "GET",
        "/api/import/drafts",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    assert_eq!(r.json()[0]["keys"], json!(["A"]));
}

#[tokio::test]
async fn review_bad_custom_service_is_skipped() {
    let e = env();
    exec(
        &e.store,
        "INSERT INTO custom_services(slug,definition_encrypted) VALUES ('bad','enc:bad')",
    );
    assert_eq!(
        send(
            &e.app,
            "GET",
            "/api/image-updates",
            Who::Cookie(&e.owner),
            None
        )
        .await
        .status,
        200
    );
}

#[tokio::test]
async fn review_bad_settings_can_be_replaced() {
    let e = env();
    for value in ["{", "[]"] {
        e.store.set_config("image_updates", value).unwrap();
        let r = send(
            &e.app,
            "GET",
            "/api/image-updates",
            Who::Cookie(&e.owner),
            None,
        )
        .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["settings"]["mode"], "off");
        let r = send(
            &e.app,
            "PUT",
            "/api/image-updates",
            Who::Cookie(&e.owner),
            Some(json!({"mode":"notify","hour":5})),
        )
        .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["settings"]["mode"], "notify");
    }
}

#[tokio::test]
async fn review_export_errors_use_locale() {
    let e = env();
    for (query, expected) in [
        ("start=bad", "start debe tener el formato YYYY-MM-DD."),
        (
            "currency=xyz",
            "La moneda debe tener tres letras mayúsculas, como USD.",
        ),
    ] {
        let r = send_full(
            &e.app,
            "GET",
            &format!("/api/earnings/income.csv?{query}"),
            Who::Cookie(&e.owner),
            None,
            None,
            &[("accept-language", "es")],
        )
        .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json(), detail(expected));
    }
}

#[tokio::test]
async fn review_deep_extra_is_ignored_but_validation_cannot_echo_it() {
    let e = env();
    let nested = format!("{}0{}", r#"{"x":"#.repeat(10_000), "}".repeat(10_000));
    for (field, status) in [("ignored", 404), ("role", 500)] {
        let raw = format!(r#"{{"role":"viewer","{field}":{nested}}}"#);
        let r = send_full(
            &e.app,
            "PATCH",
            "/api/users/42",
            Who::Bearer(ADMIN_KEY),
            Some(raw.as_bytes()),
            Some("application/json"),
            &[],
        )
        .await;
        assert_eq!(r.status, status);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_two_owners_cannot_demote_each_other() {
    let e = env();
    exec(&e.store, "UPDATE users SET role='owner' WHERE id=2");
    let req = Request::post("/login")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "username=writer&password={pw}",
            pw = "StrongPass123%21"
        )))
        .unwrap();
    let response = e.app.clone().oneshot(req).await.unwrap();
    let other = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let attempt = |cookie: String, target: &'static str| {
        let router = e.app.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            gate.wait().await;
            send(
                &router,
                "PATCH",
                target,
                Who::Cookie(&cookie),
                Some(json!({"role":"viewer"})),
            )
            .await
            .status
        })
    };
    let first = attempt(e.owner.clone(), "/api/users/2");
    let second = attempt(other, "/api/users/1");
    let statuses = [first.await.unwrap(), second.await.unwrap()];
    assert_eq!(
        statuses.iter().filter(|s| s.is_success()).count(),
        1,
        "{statuses:?}"
    );
    assert_eq!(
        count(&e.store, "SELECT COUNT(*) FROM users WHERE role='owner'"),
        1
    );
}

#[tokio::test]
async fn review_missing_record_also_needs_fleet_proof() {
    let e = env();
    worker(
        &e.store,
        "Box",
        "online",
        FRESH,
        "[]",
        r#"{"docker_available":true}"#,
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/zzz?worker_id=5",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.json(), detail(NO_CHECK));
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM config WHERE key='_removed_deployment:zzz'"
        ),
        0
    );
}

#[test]
fn pass2_reset_rechecks_actor_after_hashing() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(reset_during_account_change());
}

async fn reset_during_account_change() {
    for mutation in [
        "INSERT INTO session_revocations(user_id, revoked_before) VALUES (1, 1e10)",
        "UPDATE users SET password_changed_at=1e10 WHERE id=1",
        "UPDATE users SET role='viewer' WHERE id=1",
        "DELETE FROM users WHERE id=1",
    ] {
        let e = env();
        let hash = || text(&e.store, "SELECT password FROM users WHERE id=2");
        let before = hash();
        let reset = send(
            &e.app,
            "POST",
            "/api/users/2/password",
            Who::Cookie(&e.owner),
            Some(json!({"new_password":format!("replacement-{}", 2)})),
        );
        tokio::pin!(reset);
        // Pause the request at bcrypt and drain the only blocking worker.
        tokio::select! { biased; _ = &mut reset => panic!("expected bcrypt await"), () = std::future::ready(()) => {} }
        tokio::task::spawn_blocking(|| {}).await.unwrap();
        exec(&e.store, mutation);
        let r = reset.await;
        assert_eq!(r.status, 401, "{mutation}");
        assert_eq!(r.json(), detail("Not authenticated"));
        assert_eq!(r.challenge.as_deref(), Some("Bearer"));
        assert_eq!(hash(), before);
        assert_eq!(
            count(
                &e.store,
                "SELECT password_changed_at=0 FROM users WHERE id=2"
            ),
            1
        );
    }
}

#[tokio::test]
async fn last_placement_keeps_fleet_record_only_when_3x_does() {
    let e = env();
    worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
    worker(&e.store, "Other", "offline", OLD, "[]", COMPLETE);
    for (change, expect_keep) in [
        ("containers='['", false),
        ("containers='{}'", false),
        ("containers='[null]'", false),
        ("containers='[{}]'", false),
        ("containers=''", false),
        ("system_info='[]'", false),
        ("system_info='{\"docker_available\":false}'", true),
        ("system_info='{'", false),
        ("apps='['", false),
        ("system_info='{}'", false),
        (
            "system_info='{\"docker_available\":true,\"containers_listed\":false}'",
            false,
        ),
        ("containers='[{\"slug\":\"honeygain\"}]'", true),
    ] {
        exec(
            &e.store,
            "DELETE FROM deployments; DELETE FROM deployment_specs; \
             DELETE FROM config WHERE key='_removed_deployment:honeygain';",
        );
        managed(&e.store, OLD, Some(r#"{"env":{}}"#));
        let spec = text(&e.store, "SELECT spec_encrypted FROM deployments");
        exec(
            &e.store,
            &format!(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
             VALUES ('honeygain', 1, '', '{OLD}');
             UPDATE workers SET containers='[]', apps='[]', system_info='{COMPLETE}' WHERE id=2;
             UPDATE workers SET {change} WHERE id=2;"
            ),
        );
        let r = send(
            &e.app,
            "DELETE",
            "/api/deployments/honeygain?worker_id=1",
            Who::Cookie(&e.writer),
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{change}: {}", r.text);
        assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployment_specs"), 0);
        if expect_keep {
            kept(&e.store);
            assert_eq!(
                text(&e.store, "SELECT spec_encrypted FROM deployments"),
                spec,
                "{change}"
            );
            assert!(
                e.store
                    .get_config("_removed_deployment:honeygain")
                    .unwrap()
                    .is_none(),
                "{change}"
            );
        } else {
            assert_eq!(
                count(&e.store, "SELECT COUNT(*) FROM deployments"),
                0,
                "{change}"
            );
            assert!(
                e.store
                    .get_config("_removed_deployment:honeygain")
                    .unwrap()
                    .is_some(),
                "{change}"
            );
        }
    }
}

#[tokio::test]
async fn pass2_scoped_forget_only_marks_proven_removal() {
    for (other, remaining) in [(true, true), (true, false), (false, false)] {
        let e = env();
        worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
        exec(&e.store, "UPDATE workers SET id = 91 WHERE id = 1");
        managed(&e.store, OLD, None);
        if other {
            worker(
                &e.store,
                "Other",
                "offline",
                OLD,
                if remaining { "[" } else { "[]" },
                COMPLETE,
            );
            exec(&e.store, "UPDATE workers SET id = 92 WHERE name = 'Other'");
        }
        let placements = if remaining { &[91, 92][..] } else { &[91][..] };
        for &wid in placements {
            exec(
                &e.store,
                &format!(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('honeygain', {wid}, '', '{OLD}')"
                ),
            );
        }
        let r = send(
            &e.app,
            "DELETE",
            "/api/deployments/honeygain?worker_id=91",
            Who::Cookie(&e.writer),
            None,
        )
        .await;
        assert_eq!(r.status, 200);
        assert_eq!(
            count(&e.store, "SELECT COUNT(*) FROM deployment_specs"),
            i64::from(remaining)
        );
        if remaining {
            kept(&e.store);
        } else {
            assert_eq!(count(&e.store, "SELECT COUNT(*) FROM deployments"), 0);
            assert!(
                e.store
                    .get_config("_removed_deployment:honeygain")
                    .unwrap()
                    .is_some()
            );
        }
    }
}

// ---------------------------------------------------------------- S7a carried parity

async fn daily_fixture() -> LiveRates {
    use axum::{Json, response::IntoResponse};
    use std::sync::atomic::{AtomicBool, Ordering};
    let served = Arc::new(AtomicBool::new(false));
    let mock = Router::new().fallback(move |uri: axum::http::Uri| {
        let served = served.clone();
        async move {
            match uri.to_string().as_str() {
                "/v1/2026-11-03..2026-11-30?from=USD&to=EUR"
                    if !served.swap(true, Ordering::SeqCst) =>
                {
                    Json(json!({"base":"USD","rates":{"2026-11-03":{"EUR":0.91}}})).into_response()
                }
                "/v1/2024-06-03..2024-06-30?from=USD&to=EUR" => {
                    Json(json!({"base":"USD","rates":{"2024-06-01":{"EUR":0.93}}})).into_response()
                }
                "/v1/2026-11-03..2026-11-30?from=USD&to=XYZ" => {
                    Json(json!({"base":"USD","rates":{"2026-11-03":{"XYZ":0.83}}})).into_response()
                }
                s if s.ends_with("to=ZZZ") || s.ends_with("to=JPY") => {
                    StatusCode::NOT_FOUND.into_response()
                }
                _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let cfg =
        cashpilot_config::Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    cashpilot_server_jobs::ServerJobs::new(
        ServerStore::open(dir.path(), OpenOptions::default())
            .unwrap()
            .0,
        cashpilot_config::ServerSettings::read(&cfg)
            .into_result()
            .unwrap(),
        HttpClient::default(),
        EndpointOverrides::new().with_base("exchange_rates_fiat", format!("http://{addr}")),
    )
    .rates
}

#[tokio::test]
async fn s7d_provider_decides_currency_support() {
    let e = setup(Some(now()), Some(daily_fixture().await), true);
    exec(
        &e.store,
        "INSERT INTO payouts(platform,amount,currency,fx_rate_usd,detected_at,confirmed) VALUES('honeygain',12,'USD',1,'2026-11-03 08:00:00',1)",
    );
    for (unit, status) in [("JPY", 400), ("XYZ", 200)] {
        let r = send(
            &e.app,
            "GET",
            &format!("/api/earnings/income.csv?end=2026-11-30&currency={unit}"),
            Who::Cookie(&e.owner),
            None,
        )
        .await;
        assert_eq!(r.status, status, "{}", r.text);
    }
}

#[tokio::test]
async fn s7a_daily_rates_convert_and_audit_once() {
    let rates = daily_fixture().await;
    let e = setup(Some(now()), Some(rates), true);
    exec(
        &e.store,
        "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) VALUES ('honeygain', 12.0, 'USD', 1.0, 1, 'paypal', '2026-11-03 08:00:00');",
    );
    let r = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency=EUR",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.text.contains(",EUR,0.91,10.92,"), "{}", r.text);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'income_export'"
        ),
        1
    );
    let unknown = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency=ZZZ",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    let unavailable = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency=GBP",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(unavailable.status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'income_export'"
        ),
        1
    );
    let failed = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2026-11-01&end=2026-11-30&currency=EUR",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(failed.status, 502, "{}", failed.text);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action='income_export'"
        ),
        1
    );
}

#[tokio::test]
async fn s7d_historical_range_starts_at_first_record() {
    let e = setup(Some(now()), Some(daily_fixture().await), true);
    exec(
        &e.store,
        "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) VALUES ('honeygain', 10.0, 'USD', 1.0, 1, 'paypal', '2024-06-03 08:00:00');",
    );
    let historical = send(
        &e.app,
        "GET",
        "/api/earnings/income.csv?start=2024-06-01&end=2024-06-30&currency=EUR",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(historical.status, StatusCode::OK, "{}", historical.text);
    assert!(
        historical.text.contains(",EUR,0.93,9.3,"),
        "{}",
        historical.text
    );
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM audit_events WHERE action = 'income_export'"
        ),
        1
    );
}

#[tokio::test]
async fn s7a_confirmed_probe_returns_reachability_result() {
    let e = env();
    exec(
        &e.store,
        "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, client_id, expires_at) VALUES ('hash', 'box', 'announce', 'client-1', '2027-01-01 00:00:00'); INSERT INTO workers (name, url, client_id, status, key_confirmed, key_issued_at) VALUES ('box', 'http://127.0.0.1:1', 'client-1', 'online', 1, '2026-01-01 00:00:00');",
    );
    let key = e.store.fernet().encrypt_value("probe-key").unwrap();
    e.store
        .with_connection(|conn| {
            conn.execute(
                "UPDATE workers SET api_key_enc = ?1 WHERE client_id = ?2",
                rusqlite::params![key, "client-1"],
            )
        })
        .unwrap();
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/1?probe=true",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["worker"]["reachable"], false);
    assert_eq!(r.json()["worker"]["url"], "http://127.0.0.1:1");
    assert_eq!(
        r.json()["worker"]["error"],
        "Worker URL points to loopback/link-local/unspecified address"
    );
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/1",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert!(r.json()["worker"].get("api_key_enc").is_none());
    for (url, status, expected) in [
        ("", "offline", "This device only reports"),
        ("http://127.0.0.1:1", "offline", "Worker is offline"),
        (
            "https://169.254.169.254",
            "online",
            "Worker URL points to a cloud metadata address",
        ),
        (
            "https://[::ffff:127.0.0.1]",
            "online",
            "Worker URL points to loopback",
        ),
        (
            "http://example.org",
            "online",
            "This worker's address is plain",
        ),
        ("ftp://worker", "online", "Invalid worker URL scheme"),
    ] {
        exec(
            &e.store,
            &format!("UPDATE workers SET url='{url}', status='{status}'"),
        );
        let r = send(
            &e.app,
            "GET",
            "/api/fleet/enrollment-tokens/1?probe=true",
            Who::Cookie(&e.owner),
            None,
        )
        .await;
        assert!(
            r.json()["worker"]["error"]
                .as_str()
                .unwrap()
                .starts_with(expected),
            "{}",
            r.text
        );
    }
    exec(
        &e.store,
        "UPDATE workers SET url='http://10.0.0.5',api_key_enc=NULL,status='online'",
    );
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/1?probe=true",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert!(
        r.json()["worker"]["error"]
            .as_str()
            .unwrap()
            .starts_with("This server can no longer read this worker's key")
    );
}

#[tokio::test]
async fn s7a_scoped_forget_recomputes_missing_alert_with_healthy_copy() {
    let e = env();
    let blob = e.store.fernet().encrypt_value("{}").unwrap();
    exec(
        &e.store,
        &format!(
            r#"INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('scoped-forget-healthy', '', '2026-01-01 00:00:00', 'managed'); INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('scoped-forget-healthy', 1, '{blob}', '2026-01-01 00:00:00'); INSERT INTO workers (id, name, client_id, status, last_heartbeat, containers, system_info) VALUES (1, 'box-a', 'cid-a', 'online', '2026-12-15 11:59:00', '[]', '{{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}}'); INSERT INTO workers (id, name, client_id, status, last_heartbeat, containers, system_info) VALUES (2, 'box-b', 'cid-b', 'online', '2026-12-15 11:00:00', '[{{"slug":"scoped-forget-healthy","status":"running"}}]', '{{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}}'); INSERT INTO alerts (kind, subject, message) VALUES ('missing', 'scoped-forget-healthy', 'missing');"#
        ),
    );
    let r = send(
        &e.app,
        "DELETE",
        "/api/deployments/scoped-forget-healthy?worker_id=1",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM alerts WHERE kind = 'missing' AND subject = 'scoped-forget-healthy'"
        ),
        0
    );
}

#[tokio::test]
async fn s7c_deploy_lock_waiting_owner_serializes() {
    let guard = cashpilot_server::deployment_forget::acquire_deploy_lock("wait-lock", Some(1))
        .expect("first lock");
    let waiter = tokio::spawn(async {
        cashpilot_server::deployment_forget::acquire_deploy_lock_waiting("wait-lock", Some(1))
            .await
            .expect("waiting lock")
    });
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished());
    drop(guard);
    let second = waiter.await.unwrap();
    drop(second);
}

#[test]
fn s7c_forget_running_check_precedes_deploy_lock() {
    let _guard = cashpilot_server::deployment_forget::acquire_deploy_lock("lock-running", Some(1))
        .expect("lock");
    let e = env();
    exec(
        &e.store,
        r#"INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('lock-running', '', '2026-01-01 00:00:00', 'managed'); INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('lock-running', 1, 'encrypted', '2026-01-01 00:00:00'); INSERT INTO workers (id, name, client_id, status, last_heartbeat, containers, system_info) VALUES (1, 'box-a', 'cid-a', 'online', '2026-12-15 11:59:00', '[{"slug":"lock-running","status":"running"}]', '{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}');"#,
    );
    let result = cashpilot_server::deployment_forget::forget(
        &e.store,
        "lock-running",
        &cashpilot_server::deployment_forget::WorkerArg::One(1),
        now(),
    );
    assert!(matches!(
        result,
        Err(cashpilot_server::deployment_forget::Refusal::Conflict(
            "api.still_runs_box_remove_there",
            _
        ))
    ));
}

#[test]
fn s7a_forget_observes_shared_deploy_lock() {
    let _guard = cashpilot_server::deployment_forget::acquire_deploy_lock("lock-only", Some(1))
        .expect("lock");
    let e = env();
    exec(
        &e.store,
        "INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('lock-only', '', '2026-01-01 00:00:00', 'managed'); INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('lock-only', 1, 'encrypted', '2026-01-01 00:00:00');",
    );
    let result = cashpilot_server::deployment_forget::forget(
        &e.store,
        "lock-only",
        &cashpilot_server::deployment_forget::WorkerArg::One(1),
        now(),
    );
    assert!(matches!(
        result,
        Err(cashpilot_server::deployment_forget::Refusal::Conflict(
            "app.attn.no_missing_check",
            _
        ))
    ));
}

#[test]
fn s7c_forget_keeps_alert_for_a_second_missing_placement() {
    let e = env();
    exec(
        &e.store,
        r#"INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('three-box', '', '2026-01-01 00:00:00', 'managed'); INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('three-box', 1, '', '2026-01-01 00:00:00'), ('three-box', 2, '', '2026-01-01 00:00:00'), ('three-box', 3, '', '2026-01-01 00:00:00'); INSERT INTO workers (id, name, client_id, status, last_heartbeat, containers, system_info) VALUES (1, 'box-a', 'cid-a', 'online', '2026-12-15 11:59:00', '[]', '{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}'), (2, 'box-b', 'cid-b', 'online', '2026-12-15 11:00:00', '[{"slug":"three-box","status":"running"}]', '{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}'), (3, 'box-c', 'cid-c', 'online', '2026-12-15 11:00:00', '[]', '{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}'); INSERT INTO alerts (kind, subject, message) VALUES ('missing', 'three-box', 'missing');"#,
    );
    let result = cashpilot_server::deployment_forget::forget(
        &e.store,
        "three-box",
        &cashpilot_server::deployment_forget::WorkerArg::One(1),
        now(),
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM alerts WHERE kind = 'missing' AND subject = 'three-box'"
        ),
        1
    );
}

// Select the host's own LAN address without sending any datagram. A
// loopback worker URL is refused by 3.x before the HTTP request.
async fn worker_reply(body: &'static str, status: StatusCode) -> Value {
    use std::net::UdpSocket;
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let ip = socket.local_addr().unwrap().ip();
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock = Router::new().route(
        "/api/status",
        axum::routing::get(move |headers: axum::http::HeaderMap| async move {
            if headers.get("authorization").and_then(|v| v.to_str().ok())
                != Some("Bearer probe-key")
                || headers.get("accept-language").and_then(|v| v.to_str().ok()) != Some("en")
            {
                return (StatusCode::UNAUTHORIZED, "");
            }
            (status, body)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let e = env();
    let key = e.store.fernet().encrypt_value("probe-key").unwrap();
    exec(
        &e.store,
        &format!(
            "INSERT INTO enrollment_tokens (token_hash,name,upgrade_mode,client_id,expires_at) VALUES ('hash','box','announce','client-1','2027-01-01 00:00:00'); INSERT INTO workers(name,url,client_id,status,key_confirmed,key_issued_at,api_key_enc) VALUES ('box','http://{addr}','client-1','online',1,'2026-01-01 00:00:00','{key}');"
        ),
    );
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/1?probe=true",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    server.abort();
    assert_eq!(r.status, 200, "{}", r.text);
    r.json()["worker"].clone()
}

#[tokio::test]
async fn s7b_confirmed_probe_matching_client_id_is_reachable() {
    let worker = worker_reply(r#"{"client_id":"client-1"}"#, StatusCode::OK).await;
    assert_eq!(worker["reachable"], true, "{worker}");
    assert!(worker.get("url").is_none() && worker.get("api_key_enc").is_none());
}

#[tokio::test]
async fn s7b_confirmed_probe_mismatched_client_id_is_unreachable() {
    for body in [r#"{"client_id":"another-worker"}"#, "not json"] {
        let worker = worker_reply(body, StatusCode::OK).await;
        assert_eq!(worker["reachable"], false);
        assert_eq!(worker["error"], "Worker communication failed");
    }
    let worker = worker_reply("", StatusCode::UNAUTHORIZED).await;
    assert!(
        worker["error"]
            .as_str()
            .unwrap()
            .starts_with("The worker refused the key")
    );
}

#[test]
fn s7d_unrecorded_forget_ignores_other_worker_lock() {
    use cashpilot_server::deployment_forget::{WorkerArg, acquire_deploy_lock, forget};
    let _guard = acquire_deploy_lock("unrecorded", Some(1)).unwrap();
    let e = env();
    forget(&e.store, "unrecorded", &WorkerArg::One(2), now()).unwrap();
}

#[tokio::test]
async fn backup_confirm_json_recursion_is_internal_error() {
    let e = env();
    let raw = format!("{}0{}", "[".repeat(200_000), "]".repeat(200_000));
    let r = send_full(
        &e.app,
        "POST",
        "/api/payout-registry/storj/backup-confirm",
        Who::Cookie(&e.owner),
        Some(raw.as_bytes()),
        Some("application/json"),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.text, "Internal Server Error");
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM state_backups"), 0);
}

#[tokio::test]
async fn cr1_fatal_at_utf8_byte_19_does_not_panic() {
    let e = env();
    let containers = serde_json::json!([{
        "slug": "honeygain",
        "status": "running",
        "image": "honeygain/honeygain:latest",
        "fatal": "account_disabled",
        "fatal_at": "2026-12-15 11:59:3\u{00e9}"
    }])
    .to_string();
    worker(&e.store, "Box", "online", FRESH, &containers, COMPLETE);
    let r = send(
        &e.app,
        "GET",
        "/api/services/deployed",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

#[tokio::test]
async fn cr1_probe_rejects_backslash_userinfo_host_mismatch() {
    let e = env();
    let w = worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        &format!(
            "INSERT INTO enrollment_tokens (id, token_hash, name, created_at, expires_at, used_at, client_id) \
             VALUES (99, 'h99', 'n99', datetime('now'), datetime('now', '+1 hour'), datetime('now'), 'cid-Box'); \
             UPDATE workers SET key_confirmed = 1, url = 'http://93.184.216.34\\@10.0.0.1' WHERE id = {w};"
        ),
    );
    let r = send(
        &e.app,
        "GET",
        "/api/fleet/enrollment-tokens/99?probe=true",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    assert_eq!(body["worker"]["reachable"], false);
    let err = body["worker"]["error"].as_str().unwrap_or("");
    assert!(
        err.contains("plain http://"),
        "expected plain-HTTP refusal before key decryption, got: {err:?}"
    );
}

#[tokio::test]
async fn cr1_deployed_degrades_when_config_table_unreadable() {
    let e = env();
    let containers = serde_json::json!([{
        "slug": "honeygain",
        "status": "running",
        "image": "honeygain/honeygain:latest"
    }])
    .to_string();
    worker(&e.store, "Box", "online", FRESH, &containers, COMPLETE);
    exec(&e.store, "DROP TABLE config");
    let r = send(
        &e.app,
        "GET",
        "/api/services/deployed",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json().as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cr1_deployed_skips_missing_when_placements_unreadable() {
    let e = env();
    worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    managed(&e.store, "2020-01-01 00:00:00", None);
    exec(&e.store, "DROP TABLE deployment_specs");
    let r = send(
        &e.app,
        "GET",
        "/api/services/deployed",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(
        r.json().as_array().unwrap().is_empty(),
        "placement read failure must not classify deployment as missing: {}",
        r.text
    );
}

#[tokio::test]
async fn cr1_login_multipart_counts_unclosed_1001st_text_field_at_headers() {
    let e = env();
    let boundary = "CR1BOUNDARY";
    let mut body = String::new();
    let user_val = format!("{}{}", "own", "er");
    let pass_val = format!("{}{}", "test-", "val-123");
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\n{user_val}\r\n"
    ));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{pass_val}\r\n"
    ));
    for i in 0..998 {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"f{i}\"\r\n\r\nx\r\n"
        ));
    }
    // 1,001st text field with completed headers but unclosed body at EOF.
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"extra\"\r\n\r\nunclosed"
    ));
    let ct = format!("multipart/form-data; boundary={boundary}");
    let r = send_full(
        &e.app,
        "POST",
        "/login",
        Who::Anon,
        Some(body.as_bytes()),
        Some(&ct),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert_eq!(
        r.json(),
        detail("Too many fields. Maximum number of fields is 1000.")
    );
}

#[tokio::test]
async fn cr2_collect_redacts_provider_error_before_storing_and_serving() {
    use axum::{Json, Router, routing::any};
    use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
    use cashpilot_config::{Env, ServerSettings};
    use cashpilot_server_jobs::{ServerJobs, jobs};

    let e = env();
    let tok_val = format!("{}_{}_{}", "tok", "secret", "999");
    let bearer_val = format!("{}{}", "abcDEF", "123456");
    let dev_id = format!("sdk-node-{}", "0123456789abcdef".repeat(2));
    let raw_error = format!(
        "HTTP 401 for https://api.example.test?token={tok_val}&x=1 bearer {bearer_val} {dev_id}"
    );
    // Exact output of 3.x app/notify.py:redact(raw_error).
    let expected =
        "HTTP 401 for https://api.example.test?token=<redacted>&x=1 bearer <redacted> ...cdef";

    let raw_for_mock = raw_error.clone();
    let mock_app = Router::new().fallback(any(move || {
        let msg = raw_for_mock.clone();
        async move { Json(json!({ "error": msg })) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });
    let base = format!("http://{addr}");

    let oauth_val = format!("{}_{}", "oauth", "sample");
    e.store
        .set_config("earnapp_oauth_token", &oauth_val)
        .unwrap();
    exec(
        &e.store,
        "INSERT INTO deployments (slug, container_id, spec_encrypted, deployed_at, status)          VALUES ('earnapp', '', '', '2026-12-01 00:00:00', 'running')",
    );

    let settings = ServerSettings::read(&Env::from_pairs::<&str, &str>([]))
        .into_result()
        .unwrap();
    let jobs = ServerJobs::new(
        (*e.store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new().with_base("earnapp", &base),
    );
    let _ = jobs::collect::run_collect(&jobs, None).await;
    server_handle.abort();

    let stored = text(
        &e.store,
        "SELECT message FROM alerts WHERE kind = 'collector' AND subject = 'earnapp'",
    )
    .expect("collector alert row must be stored");
    assert_eq!(
        stored, expected,
        "stored alert row must be redacted like 3.x"
    );

    let r = send(
        &e.app,
        "GET",
        "/api/collector-alerts",
        Who::Cookie(&e.owner),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    let alert = body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "collector" && a["platform"] == "earnapp")
        .expect("earnapp collector alert in /api/collector-alerts");
    assert_eq!(alert["error"], json!(expected));
}

#[tokio::test]
async fn forget_last_placement_matches_3x_matrix_with_other_worker() {
    let e = env();
    worker(&e.store, "Target", "online", FRESH, "[]", COMPLETE);
    worker(&e.store, "Other", "offline", OLD, "[]", COMPLETE);
    let cases: &[(&str, &str, &str, Option<&str>, bool)] = &[
        // (label, status, system_info, containers, expect_keep_shared_row)
        (
            "offline|docker=true|complete|absent",
            "offline",
            COMPLETE,
            Some("[]"),
            false,
        ),
        (
            "offline|docker=true|complete|present",
            "offline",
            COMPLETE,
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "offline|docker=true|partial|absent",
            "offline",
            r#"{"docker_available":true,"containers_listed":false}"#,
            Some("[]"),
            false,
        ),
        (
            "offline|docker=true|partial|present",
            "offline",
            r#"{"docker_available":true,"containers_listed":false}"#,
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "offline|docker=true|absent_empty|absent",
            "offline",
            r#"{"docker_available":true}"#,
            Some(""),
            false,
        ),
        (
            "offline|docker=true|malformed|absent",
            "offline",
            r#"{"docker_available":true}"#,
            Some("["),
            false,
        ),
        (
            "offline|docker=false|absent|absent",
            "offline",
            r#"{"docker_available":false}"#,
            Some("[]"),
            true,
        ),
        (
            "offline|docker=false|complete|present",
            "offline",
            r#"{"docker_available":false,"containers_listed":true}"#,
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "offline|docker=absent|absent|absent",
            "offline",
            "{}",
            Some("[]"),
            false,
        ),
        (
            "offline|docker=absent|absent|present",
            "offline",
            "{}",
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "offline|docker=absent|partial|absent",
            "offline",
            r#"{"containers_listed":false}"#,
            Some("[]"),
            false,
        ),
        (
            "offline|docker=absent|complete|absent",
            "offline",
            r#"{"containers_listed":true}"#,
            Some("[]"),
            false,
        ),
        (
            "online|docker=true|complete|absent",
            "online",
            COMPLETE,
            Some("[]"),
            false,
        ),
        (
            "online|docker=true|complete|present",
            "online",
            COMPLETE,
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "online|docker=true|partial|absent",
            "online",
            r#"{"docker_available":true,"containers_listed":false}"#,
            Some("[]"),
            false,
        ),
        (
            "online|docker=true|partial|present",
            "online",
            r#"{"docker_available":true,"containers_listed":false}"#,
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "online|docker=false|absent|absent",
            "online",
            r#"{"docker_available":false}"#,
            Some("[]"),
            true,
        ),
        (
            "online|docker=absent|absent|absent",
            "online",
            "{}",
            Some("[]"),
            false,
        ),
        (
            "online|docker=absent|absent|present",
            "online",
            "{}",
            Some(r#"[{"slug":"honeygain","status":"running"}]"#),
            true,
        ),
        (
            "offline|android+false|absent|absent",
            "offline",
            r#"{"device_type":"android","docker_available":false}"#,
            Some("[]"),
            false,
        ),
        (
            "offline|desktop+false|absent|absent",
            "offline",
            r#"{"device_type":"desktop","docker_available":false}"#,
            Some("[]"),
            false,
        ),
        (
            "offline|sys_info_bad|absent|absent",
            "offline",
            "{",
            Some("[]"),
            false,
        ),
        (
            "offline|containers_obj|absent|absent",
            "offline",
            r#"{"docker_available":true}"#,
            Some("{}"),
            false,
        ),
        (
            "offline|entry_no_slug|absent|absent",
            "offline",
            r#"{"docker_available":true}"#,
            Some("[{}]"),
            false,
        ),
    ];
    for &(label, status, sys_info, containers, expect_keep) in cases {
        e.store.with_connection(|conn| {
            conn.execute("DELETE FROM deployments WHERE slug='honeygain'", [])
                .unwrap();
            conn.execute("DELETE FROM deployment_specs WHERE slug='honeygain'", [])
                .unwrap();
            conn.execute(
                "DELETE FROM config WHERE key='_removed_deployment:honeygain'",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO deployments (slug, container_id, deployed_at, status, spec_encrypted) \
                 VALUES ('honeygain', '', ?1, 'managed', '')",
                [OLD],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
                 VALUES ('honeygain', 1, '', ?1)",
                [OLD],
            )
            .unwrap();
            conn.execute(
                "UPDATE workers SET status=?1, system_info=?2, containers=?3, apps='[]' WHERE id=2",
                rusqlite::params![status, sys_info, containers],
            )
            .unwrap();
        });
        let r = send(
            &e.app,
            "DELETE",
            "/api/deployments/honeygain?worker_id=1",
            Who::Cookie(&e.writer),
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{label}: {}", r.text);
        assert_eq!(
            count(&e.store, "SELECT COUNT(*) FROM deployment_specs"),
            0,
            "{label}: placement must always be removed"
        );
        let shared = count(
            &e.store,
            "SELECT COUNT(*) FROM deployments WHERE slug='honeygain'",
        );
        let removed_mark = e
            .store
            .get_config("_removed_deployment:honeygain")
            .unwrap()
            .is_some();
        assert_eq!(
            shared == 1,
            expect_keep,
            "{label}: shared row expected keep={expect_keep}, got count={shared}"
        );
        assert_eq!(
            removed_mark, !expect_keep,
            "{label}: _removed_deployment marker mismatch"
        );
    }
}

#[path = "s4_review_fixes/account_passwords.rs"]
mod account_passwords;
#[path = "s4_review_fixes/failed_reads.rs"]
mod failed_reads;
#[path = "s4_review_fixes/s7b.rs"]
mod s7b;
