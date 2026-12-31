//! End-to-end HTTP tests for `POST /api/services/{slug}/drift/ignore` (`app/main.py:4641-4663`)
//! and the carried `GET /api/services/deployed` (`501`, see `rust/PLAN.md` §7).
//!
//! The validation table is what 3.x answered (FastAPI TestClient on `app.main.app`, pydantic
//! 2.13.4 / pydantic-core 2.46.4) for the same query strings, with the key it stored.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

/// 3.x `drift.catalog_fingerprint(catalog.get_service("bitping"))` on this catalog.
const BITPING_FINGERPRINT: &str = "93564572112540ea";

fn runtime_token(tag: &str) -> String {
    format!("cp-test-{tag}-{}", std::process::id())
}

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    admin_key: String,
    reader_key: String,
    fleet_key: String,
    viewer_cookie: String,
    writer_cookie: String,
}

fn setup_env() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let secret = Secret::new(runtime_token("session"));
    let admin_key = runtime_token("admin");
    let reader_key = runtime_token("reader");
    let fleet_key = runtime_token("fleet");

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: secret,
        bearer: BearerKeys {
            admin: Some(Secret::new(admin_key.clone())),
            readonly: Some(Secret::new(reader_key.clone())),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 30,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: Some(Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap()),
    })
    .unwrap();

    let (viewer_id, writer_id) = store
        .with_connection(|conn| -> rusqlite::Result<(i64, i64)> {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('viewer1', 'unused', 'viewer')",
                [],
            )?;
            let vid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('writer1', 'unused', 'writer')",
                [],
            )?;
            let wid = conn.last_insert_rowid();
            Ok((vid, wid))
        })
        .unwrap();
    let viewer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(viewer_id, "viewer1", Role::Viewer)
    );
    let writer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(writer_id, "writer1", Role::Writer)
    );

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        admin_key,
        reader_key,
        fleet_key,
        viewer_cookie,
        writer_cookie,
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(key) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn deployed_answers_200_array_for_the_reader_key() {
    let env = setup_env();
    let (status, _) = send(&env.app, Method::GET, "/api/services/deployed", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.reader_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "[]");
}

#[tokio::test]
async fn drift_ignore_stores_the_3x_key_and_keeps_earlier_mutes() {
    let env = setup_env();
    env.store
        .set_drift_ignored(&BTreeMap::from([(
            "earnapp|3".to_owned(),
            "abc".to_owned(),
        )]))
        .unwrap();
    let (status, body) = send(
        &env.app,
        Method::POST,
        "/api/services/bitping/drift/ignore?worker_id=7",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"status":"ignored"}"#);
    assert_eq!(
        env.store.get_drift_ignored().unwrap(),
        BTreeMap::from([
            ("bitping|7".to_owned(), BITPING_FINGERPRINT.to_owned()),
            ("earnapp|3".to_owned(), "abc".to_owned()),
        ])
    );
}

enum Query {
    None,
    /// One `worker_id` value, form-encoded.
    Value(String),
    /// A query string as sent.
    Raw(String),
}

const INT_PARSING: &str = r#"{"detail":[{"type":"int_parsing","loc":["query","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"}]}"#;
const INT_PARSING_SIZE: &str = r#"{"detail":[{"type":"int_parsing_size","loc":["query","worker_id"],"msg":"Unable to parse input string as an integer, exceeded maximum size"}]}"#;
const MISSING: &str =
    r#"{"detail":[{"type":"missing","loc":["query","worker_id"],"msg":"Field required"}]}"#;
const IGNORED: &str = r#"{"status":"ignored"}"#;

#[tokio::test]
async fn drift_ignore_reads_worker_id_as_3x_does() {
    let env = setup_env();
    let cases: Vec<(Query, u16, &str, Option<String>)> = vec![
        (Query::Value("abc".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("1.0".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("1.5".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value(" 1 ".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("1e3".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("99999999999999999999".to_owned()),
            200,
            IGNORED,
            Some("bitping|99999999999999999999".to_owned()),
        ),
        (
            Query::Value("-99999999999999999999".to_owned()),
            200,
            IGNORED,
            Some("bitping|-99999999999999999999".to_owned()),
        ),
        (
            Query::Value("9223372036854775808".to_owned()),
            200,
            IGNORED,
            Some("bitping|9223372036854775808".to_owned()),
        ),
        (
            Query::Value("-9223372036854775809".to_owned()),
            200,
            IGNORED,
            Some("bitping|-9223372036854775809".to_owned()),
        ),
        (Query::Value("".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("+1".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("0x10".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("1_000".to_owned()),
            200,
            IGNORED,
            Some("bitping|1000".to_owned()),
        ),
        (
            Query::Value("01".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("\u{661}".to_owned()), 422, INT_PARSING, None),
        (Query::Value("true".to_owned()), 422, INT_PARSING, None),
        (Query::Value("1.0e0".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("-0".to_owned()),
            200,
            IGNORED,
            Some("bitping|0".to_owned()),
        ),
        (
            Query::Value("2.00".to_owned()),
            200,
            IGNORED,
            Some("bitping|2".to_owned()),
        ),
        (Query::Value("1. ".to_owned()), 422, INT_PARSING, None),
        (Query::Value("inf".to_owned()), 422, INT_PARSING, None),
        (Query::Value("nan".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("1.000000000000000001".to_owned()),
            422,
            INT_PARSING,
            None,
        ),
        (
            Query::Value("123456789012345678901234567890.0".to_owned()),
            200,
            IGNORED,
            Some("bitping|123456789012345678901234567890".to_owned()),
        ),
        (
            Query::Value("-1.0".to_owned()),
            200,
            IGNORED,
            Some("bitping|-1".to_owned()),
        ),
        (
            Query::Value("00001.0".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("1.".to_owned()), 422, INT_PARSING, None),
        (Query::Value(".0".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("0.0".to_owned()),
            200,
            IGNORED,
            Some("bitping|0".to_owned()),
        ),
        (Query::None, 422, MISSING, None),
        (
            Query::Raw("worker_id=abc&worker_id=7".to_owned()),
            200,
            IGNORED,
            Some("bitping|7".to_owned()),
        ),
        (
            Query::Value(format!("{}{}{}", "", "1".repeat(4301), "")),
            422,
            INT_PARSING_SIZE,
            None,
        ),
        (
            Query::Value(format!("{}{}{}", "-", "1".repeat(4300), "")),
            422,
            INT_PARSING_SIZE,
            None,
        ),
        (
            Query::Value(format!("{}{}{}", " ", "1".repeat(4301), "")),
            422,
            INT_PARSING,
            None,
        ),
        (
            Query::Value(format!("{}{}{}", "", "1".repeat(4299), ".0")),
            200,
            IGNORED,
            Some(format!("{}{}{}", "bitping|", "1".repeat(4299), "")),
        ),
        (
            Query::Value("\u{a0}1\u{a0}".to_owned()),
            200,
            IGNORED,
            Some("bitping|1".to_owned()),
        ),
        (Query::Value("1\u{200b}".to_owned()), 422, INT_PARSING, None),
        (
            Query::Value("0_0".to_owned()),
            200,
            IGNORED,
            Some("bitping|0".to_owned()),
        ),
        (
            Query::Value("-0_1.000".to_owned()),
            200,
            IGNORED,
            Some("bitping|-1".to_owned()),
        ),
        (
            Query::Value("+0".to_owned()),
            200,
            IGNORED,
            Some("bitping|0".to_owned()),
        ),
        (
            Query::Value("00".to_owned()),
            200,
            IGNORED,
            Some("bitping|0".to_owned()),
        ),
        (Query::Value("0.".to_owned()), 422, INT_PARSING, None),
        (Query::Value("1 2".to_owned()), 422, INT_PARSING, None),
        (
            Query::Raw("worker_id=1&worker_id=abc".to_owned()),
            422,
            INT_PARSING,
            None,
        ),
        (
            Query::Raw("worker_id=%2B5".to_owned()),
            200,
            IGNORED,
            Some("bitping|5".to_owned()),
        ),
        (
            Query::Raw("worker_id=+5".to_owned()),
            200,
            IGNORED,
            Some("bitping|5".to_owned()),
        ),
        (
            Query::Raw("worker_id=%FF".to_owned()),
            422,
            INT_PARSING,
            None,
        ),
        (Query::Raw("Worker_id=1".to_owned()), 422, MISSING, None),
        (Query::Raw("worker_id".to_owned()), 422, INT_PARSING, None),
        (Query::Raw("worker_id=".to_owned()), 422, INT_PARSING, None),
        (
            Query::Raw("worker_id=4&x=1".to_owned()),
            200,
            IGNORED,
            Some("bitping|4".to_owned()),
        ),
    ];
    let mut bad = Vec::new();
    for (query, want_status, want_body, want_key) in cases {
        env.store.set_drift_ignored(&BTreeMap::new()).unwrap();
        let path = match &query {
            Query::None => "/api/services/bitping/drift/ignore".to_owned(),
            Query::Value(v) => format!(
                "/api/services/bitping/drift/ignore?worker_id={}",
                url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>()
            ),
            Query::Raw(q) => format!("/api/services/bitping/drift/ignore?{q}"),
        };
        let (status, body) = send(&env.app, Method::POST, &path, Some(&env.admin_key), None).await;
        let stored: Vec<(String, String)> =
            env.store.get_drift_ignored().unwrap().into_iter().collect();
        let want_stored: Vec<(String, String)> = want_key
            .into_iter()
            .map(|k| (k, BITPING_FINGERPRINT.to_owned()))
            .collect();
        if status.as_u16() != want_status || body != want_body || stored != want_stored {
            let shown: String = path.chars().take(80).collect();
            bad.push(format!("{shown}: {status} {body} {stored:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[tokio::test]
async fn drift_ignore_validates_roles_then_query_then_slug() {
    let env = setup_env();
    let path = "/api/services/bitping/drift/ignore?worker_id=7";

    let (status, _) = send(&env.app, Method::POST, path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Non-owner roles -> 403 (3.x Depends(_require_owner)), before the query is read.
    for (bearer, cookie) in [
        (Some(env.reader_key.as_str()), None),
        (Some(env.fleet_key.as_str()), None),
        (None, Some(env.viewer_cookie.as_str())),
        (None, Some(env.writer_cookie.as_str())),
    ] {
        for uri in [path, "/api/services/bitping/drift/ignore?worker_id=x"] {
            let (status, _) = send(&env.app, Method::POST, uri, bearer, cookie).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
    }

    // The query is validated before the slug is looked up (3.x answers 422 here).
    let (status, body) = send(
        &env.app,
        Method::POST,
        "/api/services/no-such-slug/drift/ignore?worker_id=abc",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, INT_PARSING);

    let (status, body) = send(
        &env.app,
        Method::POST,
        "/api/services/no-such-slug/drift/ignore?worker_id=7",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "detail": "Service 'no-such-slug' not found" })
    );
    assert!(env.store.get_drift_ignored().unwrap().is_empty());
}

/// The first copy of the only service on a box whose heartbeat reported it with this image.
async fn deployed_mysterium(image: &str, caps: Value) -> Value {
    let env = setup_env();
    let catalog = cashpilot_catalog::Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (std::path::PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .expect("bundled catalog");
    let docker = &catalog.get("mysterium").unwrap().data()["docker"];
    let wanted = docker["image"].as_str().unwrap();
    let earlier = docker["earlier_images"][0].as_str().unwrap();
    let image = image
        .replace("WANTED", wanted.split('@').next().unwrap())
        .replace("EARLIER", earlier);
    let mut ports = vec!["4449/tcp".to_owned()];
    ports.extend((23000..=23029).map(|port| format!("{port}/udp")));
    let env_keys: Vec<&str> = docker["env"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["key"].as_str())
        .collect();
    let containers = json!([{
        "slug": "mysterium", "name": "cashpilot-mysterium", "container_id": "c1",
        "status": "running", "image": image, "deployed_by": "worker", "instance": 1,
        "network": "cashpilot-isolated",
        "shape": {
            "image": image, "cap_add": caps, "devices": ["/dev/net/tun"], "privileged": false,
            "network_mode": "cashpilot-isolated", "restart_policy": "no", "gpu": [],
            "mounts": ["/var/lib/mysterium-node"], "env_keys": env_keys,
            "ports": ports,
        },
    }]);
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info, last_heartbeat) \
             VALUES (1, 'cid', 'box', 'http://10.0.0.1:8081', 'online', ?1, ?2, '2026-12-20 12:00:00')",
            [
                containers.to_string(),
                json!({"docker_available": true, "containers_listed": true}).to_string(),
            ],
        )
        .unwrap()
    });
    let uri = "/api/services/deployed";
    let (status, body) = send(&env.app, Method::GET, uri, Some(&env.reader_key), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows: Value = serde_json::from_str(&body).unwrap();
    rows[0].clone()
}

#[tokio::test]
async fn an_older_image_alone_is_an_update_and_not_a_mismatch() {
    let caps = || json!(["NET_ADMIN", "SETGID", "SETUID"]);

    let row = deployed_mysterium("EARLIER", caps()).await;
    let drift = &row["instance_details"][0]["drift"];
    assert_eq!(row["image_outdated"], true, "{row}");
    assert!(drift.is_null(), "{drift}");

    // A missing capability is a fault, with or without a newer image.
    let row = deployed_mysterium("EARLIER", json!(["NET_ADMIN"])).await;
    let drift = row["instance_details"][0]["drift"].as_array().unwrap();
    assert_eq!(drift.len(), 1, "{drift:?}");
    assert!(
        drift[0]
            .as_str()
            .unwrap()
            .contains("missing SETGID, SETUID")
    );

    // This service holds NET_ADMIN, so a build that no release pinned stays a fault.
    let unknown = format!("WANTED@sha256:{}", "a".repeat(64));
    let row = deployed_mysterium(&unknown, caps()).await;
    let drift = row["instance_details"][0]["drift"].as_array().unwrap();
    assert_eq!(drift.len(), 1, "{drift:?}");
    assert!(drift[0].as_str().unwrap().contains("the catalog pins"));

    // Somebody else's image is no older build of ours.
    let row = deployed_mysterium("example/other:1", caps()).await;
    let drift = row["instance_details"][0]["drift"].as_array().unwrap();
    assert!(drift[0].as_str().unwrap().contains("runs example/other:1"));
}
