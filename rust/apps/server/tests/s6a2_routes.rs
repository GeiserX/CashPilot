use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers_with_clients};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_owner_pw() -> String {
    format!("{}{}{}", "Owner", "Pass", 9876)
}

use cashpilot_collectors_live::{ClaimOutcome, ClaimResult};
use cashpilot_server::outside::{Client, Failure, Live, Settings};
use cashpilot_store_server::FernetKey;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
type Config = BTreeMap<String, String>;
#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
    lookups: AtomicUsize,
    node_calls: AtomicUsize,
    block: std::sync::atomic::AtomicBool,
    captcha: std::sync::atomic::AtomicBool,
    unavailable: std::sync::atomic::AtomicBool,
    listed: std::sync::Mutex<Option<Vec<Value>>>,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    download_body: std::sync::Mutex<Option<Vec<u8>>>,
    download_block: std::sync::atomic::AtomicBool,
    download_started: tokio::sync::Notify,
    download_release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Client for Fake {
    async fn reward(&self, slug: &str, _: &Config, check: bool) -> Result<ClaimOutcome, Failure> {
        assert_eq!(slug, "mysterium");
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(Failure::Unavailable);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.block.load(Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        if self.captcha.load(Ordering::SeqCst) {
            return Ok(ClaimOutcome::new(ClaimResult::Captcha));
        }
        let mut result = ClaimOutcome::new(if check {
            ClaimResult::Due
        } else {
            ClaimResult::Claimed
        });
        result.amount = Some(2.25);
        result.currency = Some("MYST");
        Ok(result)
    }
    async fn nodes(&self, slug: &str, config: &Config) -> Result<Vec<Value>, Failure> {
        self.node_calls.fetch_add(1, Ordering::SeqCst);
        if !cashpilot_collectors_live::has_credentials(slug, config) {
            return Err(Failure::Unavailable);
        }
        assert_eq!(slug, "mysterium");
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(Failure::Unavailable);
        }
        let listed = self.listed.lock().unwrap().clone();
        Ok(listed.unwrap_or_else(|| vec![json!({"name":"one"}), json!({"name":"two"})]))
    }
    async fn download(&self, _: &str) -> Result<Vec<u8>, Failure> {
        if self.download_block.load(Ordering::SeqCst) {
            self.download_started.notify_one();
            self.download_release.notified().await;
        }
        self.download_body
            .lock()
            .unwrap()
            .clone()
            .ok_or(Failure::Unavailable)
    }
    async fn lookup(&self, id: &str, ip: &str, _: &str) -> Result<Value, Failure> {
        assert_eq!(id, "proxycheck");
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(json!({(ip):{"network":{"type":"Residential"},"detections":{"risk":12}}}))
    }
}
fn oracle() -> Value {
    serde_json::from_str(include_str!("fixtures/s6a2_oracle.json")).unwrap()
}
fn seed(db: &rusqlite::Connection, key: &FernetKey, login: bool) {
    static DEFAULT_HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let hash = DEFAULT_HASH
        .get_or_init(|| hash_password(&test_owner_pw()).unwrap())
        .clone();
    db.execute_batch(include_str!("fixtures/s6a2_oracle.sql"))
        .unwrap();
    db.execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
        .unwrap();
    for (table, rows) in oracle()["seed"].as_object().unwrap() {
        for row in rows.as_array().unwrap() {
            if !login
                && table == "config"
                && row["key"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("mysterium_"))
            {
                continue;
            }
            let mut names = vec![];
            let mut values = vec![];
            for (k, v) in row.as_object().unwrap() {
                names.push(k.as_str());
                let value = if v == "$hash" {
                    hash.clone()
                } else if v == "$password" {
                    key.encrypt_value(&test_owner_pw()).unwrap()
                } else if k.ends_with("_encrypted") {
                    key.encrypt_value(&v.to_string()).unwrap()
                } else if let Some(text) = v.as_str() {
                    text.into()
                } else {
                    v.to_string()
                };
                values.push(value);
            }
            let sql = format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                names.join(","),
                vec!["?"; names.len()].join(",")
            );
            db.execute(&sql, rusqlite::params_from_iter(values))
                .unwrap();
        }
    }
    db.execute_batch("COMMIT").unwrap();
}
fn snapshot(store: &ServerStore) -> Value {
    store.with_connection(|db| {
        let mut out = json!({});
        for table in [
            "audit_events",
            "claim_log",
            "claim_state",
            "obligation_state",
            "import_drafts",
            "config",
            "deployments",
        ] {
            let mut stmt = db
                .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                .unwrap();
            let names = stmt
                .column_names()
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>();
            let rows = stmt
                .query_map([], |row| {
                    let mut obj = json!({});
                    for (i, k) in names.iter().enumerate() {
                        if matches!(
                            k.as_str(),
                            "updated_at"
                                | "imported_at"
                                | "deployed_at"
                                | "created_at"
                                | "timestamp"
                        ) {
                            continue;
                        }
                        use rusqlite::types::ValueRef::*;
                        let mut value = match row.get_ref(i)? {
                            Null => Value::Null,
                            Integer(v) => json!(v),
                            Real(v) => json!(v),
                            Text(_) => json!(row.get::<_, String>(i)?),
                            Blob(_) => panic!("unexpected blob"),
                        };
                        if value == "enc:unreadable" {
                            obj[k] = value;
                            continue;
                        }
                        if k == "env_encrypted" {
                            assert!(value.as_str().unwrap().starts_with("enc:"));
                            value = serde_json::from_str(
                                &store
                                    .fernet()
                                    .decrypt_value(value.as_str().unwrap())
                                    .unwrap(),
                            )
                            .unwrap()
                        }
                        if table == "config" && k == "value" {
                            let text = store
                                .fernet()
                                .decrypt_value(value.as_str().unwrap())
                                .unwrap();
                            value = if text == test_owner_pw() {
                                json!("$password")
                            } else {
                                json!(text)
                            }
                        }
                        obj[k] = value;
                    }
                    Ok(obj)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            out[table] = Value::Array(rows);
        }
        out
    })
}
struct Env {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: axum::Router,
    owner_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
    admin_bearer: String,
    reader: String,
    fleet: String,
    fake: Arc<Fake>,
}
fn setup() -> Env {
    setup_mode("local", true)
}
fn setup_mode(mode: &str, backup: bool) -> Env {
    setup_login(mode, backup, true)
}
fn setup_login(mode: &str, backup: bool, login: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let key = FernetKey::generate().unwrap();
    std::fs::write(dir.path().join(".fernet_key"), key.as_base64()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("cashpilot.db")).unwrap();
    seed(&db, &key, login);
    drop(db);
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: backup.then_some(key.as_base64()),
            ..Default::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let fake = Arc::new(Fake::default());
    let ro_key = format!("ro-s6a2-{}", "a".repeat(12));
    let adm_key = format!("adm-s6a2-{}", "b".repeat(12));
    let flt_key = format!("flt-s6a2-{}", "c".repeat(12));
    let met_key = format!("met-s6a2-{}", "d".repeat(12));

    let routers = build_routers_with_clients(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new(format!("s6a2-session-{}", "0".repeat(24))),
            bearer: BearerKeys {
                readonly: Some(Secret::new(ro_key.clone())),
                admin: Some(Secret::new(adm_key.clone())),
                fleet: Some(Secret::new(flt_key.clone())),
                metrics: Some(Secret::new(met_key)),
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
            fixed_now: Some(oracle()["now"].as_str().unwrap().parse().unwrap()),
        },
        false,
        fake.clone(),
        Settings {
            mode: mode.into(),
            asn_url: if mode == "online" {
                "https://example.invalid/asn".into()
            } else {
                String::new()
            },
            reputation_url: String::new(),
        },
    )
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);
    let writer_tok = routers
        .auth
        .sessions
        .create_token(2, "writer", Role::Writer);
    let viewer_tok = routers
        .auth
        .sessions
        .create_token(3, "viewer", Role::Viewer);

    Env {
        _dir: dir,
        fake,
        reader: format!("Bearer {ro_key}"),
        fleet: format!("Bearer {flt_key}"),
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
        admin_bearer: format!("Bearer {adm_key}"),
    }
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::HOST, "localhost:8080");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
        if matches!(
            method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            b = b.header(header::ORIGIN, "http://localhost:8080");
        }
    }
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    let req = if let Some(val) = body {
        b.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&val).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    if uri.ends_with("/reveal") && status.is_success() {
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store")
    }
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!(std::str::from_utf8(&bytes).unwrap()));
    (status, parsed)
}

#[tokio::test]
async fn routes_are_mounted() {
    let e = setup();
    let mut missing = vec![];
    for (method, path) in [
        (Method::GET, "/api/proxies"),
        (Method::GET, "/api/fleet/egress-groups"),
        (Method::GET, "/api/services/honeygain/per-node-earnings"),
        (Method::POST, "/api/activity/asn/refresh"),
        (Method::POST, "/api/import/preview"),
        (Method::GET, "/api/ip-scores"),
        (Method::POST, "/api/ip-scores/refresh"),
        (Method::GET, "/api/ip-checks"),
        (Method::GET, "/api/obligations"),
        (Method::POST, "/api/obligations/honeygain/cash_out"),
        (Method::GET, "/api/claims"),
        (Method::GET, "/api/claims/honeygain/log"),
        (Method::POST, "/api/claims/honeygain/claim"),
        (Method::POST, "/api/claims/honeygain/mark"),
        (Method::POST, "/api/claims/honeygain/check"),
        (Method::PUT, "/api/claims/honeygain/auto"),
        (Method::POST, "/api/claims/honeygain/resume"),
        (Method::GET, "/api/settings/encryption-key"),
        (Method::POST, "/api/settings/encryption-key/reveal"),
        (
            Method::POST,
            "/api/settings/encryption-key/remove-data-copy",
        ),
        (Method::GET, "/api/settings/earner-secrets"),
        (Method::POST, "/api/import/apply"),
    ] {
        let (code, _) = send_json(
            &e.app,
            method.clone(),
            path,
            Some(&e.owner_cookie),
            None,
            Some(json!({})),
        )
        .await;
        if matches!(
            code,
            StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED
        ) {
            missing.push(format!("{method} {path}"));
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

/// The 3.x oracle predates 4.1's `source`, `can_switch`, and `secrets_in_config`
/// counting (where an empty `shape: {}` with no `env_keys` no longer counts as
/// keeping a password in Docker's config). Assert the 4.1 fields on every row
/// before comparing the remaining fields against the 3.x oracle.
fn normalize_earner_secrets_for_3x_oracle(path: &str, actual: &mut Value, expected: &Value) {
    if path != "/api/settings/earner-secrets" {
        return;
    }
    let Some(rows) = actual.as_array_mut() else {
        return;
    };
    let expected_rows = expected.as_array();
    for (idx, row) in rows.iter_mut().enumerate() {
        let Some(obj) = row.as_object_mut() else {
            continue;
        };
        assert_eq!(obj.remove("source"), Some(Value::Null));
        assert_eq!(obj.remove("can_switch"), Some(json!(false)));
        if obj.get("worker").and_then(Value::as_str) == Some("Zulu")
            && expected_rows
                .and_then(|r| r.get(idx))
                .and_then(|r| r.get("in_config"))
                == Some(&json!(1))
        {
            assert_eq!(
                obj.get("in_config"),
                Some(&json!(0)),
                "Zulu's empty-shape fixture must report in_config = 0 before mapping to the 3.x oracle"
            );
            obj.insert("in_config".into(), json!(1));
        }
    }
}

#[tokio::test]
async fn python_parity() {
    let env = setup();
    let mut mismatches = vec![];
    for (i, c) in oracle()["cases"].as_array().unwrap().iter().enumerate() {
        let role = c["role"].as_str().unwrap();
        let path = c["path"].as_str().unwrap();
        let (cookie, token) = match role {
            "owner" => (Some(&env.owner_cookie), None),
            "viewer" => (Some(&env.viewer_cookie), None),
            "writer" => (Some(&env.writer_cookie), None),
            "admin" => (None, Some(&env.admin_bearer)),
            "reader" => (None, Some(&env.reader)),
            "fleet" => (None, Some(&env.fleet)),
            "anonymous" => (None, None),
            _ => panic!("unknown role"),
        };
        let mut body = c["body"].clone();
        if body["step_up_password"] == "$password" {
            body["step_up_password"] = json!(test_owner_pw())
        }
        let before = snapshot(&env.store);
        let (code, mut actual) = send_json(
            &env.app,
            c["method"].as_str().unwrap().parse().unwrap(),
            path,
            cookie.map(String::as_str),
            token.map(String::as_str),
            (!body.is_null()).then_some(body),
        )
        .await;
        let mut after = snapshot(&env.store);
        after
            .as_object_mut()
            .unwrap()
            .retain(|k, v| before[k] != *v);
        if path.ends_with("/reveal") && code.is_success() {
            assert!(actual["key"].as_str() == Some(env.store.fernet().as_base64()));
            actual["key"] = json!("$active");
        }
        if actual.get("data_file").is_some() {
            assert!(
                env.store.resolved_key().unwrap().data_key_path
                    == std::path::Path::new(actual["data_file"].as_str().unwrap())
            );
            actual["data_file"] = json!("$data/.fernet_key");
        }
        normalize_earner_secrets_for_3x_oracle(path, &mut actual, &c["response"]);
        for v in [&after, &actual] {
            let text = v.to_string();
            assert!(
                !text.contains(env.store.fernet().as_base64()) && !text.contains(&test_owner_pw()),
                "secret in case {i}"
            );
        }
        if code.as_u16() as u64 != c["status"].as_u64().unwrap()
            || actual != c["response"]
            || after != c["changes"]
            || env.store.resolved_key().unwrap().data_key_path.exists() != (c["data_copy"] == true)
        {
            let mut diffs = vec![];
            compare("response", &actual, &c["response"], &mut diffs);
            compare("db", &after, &c["changes"], &mut diffs);
            mismatches.push(format!(
                "{i} {role} {path} {code} vs {} {diffs:?}",
                c["status"]
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert_eq!(env.fake.calls.load(Ordering::SeqCst), 2);
    assert_eq!(env.fake.lookups.load(Ordering::SeqCst), 0);
}
fn compare(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if a == b || out.len() >= 6 {
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for key in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                let path = format!("{path}.{key}");
                if x.contains_key(key) != y.contains_key(key) {
                    out.push(path)
                } else {
                    compare(&path, &a[key], &b[key], out)
                }
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (a, b)) in x.iter().zip(y).enumerate() {
                compare(&format!("{path}[{i}]"), a, b, out)
            }
        }
        _ => out.push(path.to_string()),
    }
}

#[tokio::test]
async fn reveal_requires_audit() {
    let env = setup();
    env.store.with_connection(|db|db.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON audit_events WHEN NEW.action='encryption_key_reveal' BEGIN SELECT RAISE(ABORT,'write failed');END;").unwrap());
    let (status, value) = send_json(
        &env.app,
        Method::POST,
        "/api/settings/encryption-key/reveal",
        Some(&env.owner_cookie),
        None,
        Some(json!({"step_up_password":test_owner_pw()})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(value.get("key").is_none());
}
#[tokio::test]
async fn refuse_only_copy_before_password() {
    let env = setup_mode("local", false);
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/api/settings/encryption-key/remove-data-copy",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(env.store.resolved_key().unwrap().data_key_path.exists());
}
#[tokio::test]
async fn online_scores_cache_and_download_failure() {
    let env = setup_mode("online", true);
    let (code, _) = send_json(
        &env.app,
        Method::POST,
        "/api/activity/asn/refresh",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::BAD_GATEWAY);
    let (code, result) = send_json(
        &env.app,
        Method::GET,
        "/api/ip-scores",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(result["scores"]["8.8.8.8"]["state"], "pending");
    assert_ne!(result["scores"]["9.9.9.9"]["state"], "pending");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            tokio::task::yield_now().await;
            if env.fake.lookups.load(Ordering::SeqCst) > 0 {
                break;
            }
        }
    })
    .await
    .unwrap();
    let (_, result) = send_json(
        &env.app,
        Method::GET,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(result["proxies"][0]["ip_score"]["state"], "fresh");
    for case in oracle()["online"].as_array().unwrap() {
        let (code, body) = send_json(
            &env.app,
            Method::GET,
            case["path"].as_str().unwrap(),
            Some(&env.owner_cookie),
            None,
            None,
        )
        .await;
        assert_eq!(json!(code.as_u16()), case["status"]);
        assert_eq!(body, case["response"], "{}", case["path"]);
    }
    let cache = rusqlite::Connection::open(env._dir.path().join("ipq-cache.sqlite")).unwrap();
    for table in ["answers", "budget", "seen"] {
        let mut stmt = cache
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let names: Vec<_> = stmt.column_names().into_iter().map(str::to_owned).collect();
        let rows: Vec<_> = stmt
            .query_map([], |r| {
                let mut obj = json!({});
                for (idx, name) in names.iter().enumerate() {
                    use rusqlite::types::ValueRef::*;
                    obj[name] = match r.get_ref(idx)? {
                        Text(_) if name == "data" => {
                            serde_json::from_str(&r.get::<_, String>(idx)?).unwrap()
                        }
                        Text(_) => json!(r.get::<_, String>(idx)?),
                        Integer(v) => json!(v),
                        Real(v) => json!(v),
                        _ => panic!("unexpected IP cache cell"),
                    };
                }
                Ok(obj)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(json!(rows), oracle()["cached"][table]);
    }
    assert_eq!(env.fake.lookups.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn key_metadata_is_owner_only() {
    let env = setup();
    let (status, _) = send_json(
        &env.app,
        Method::GET,
        "/api/settings/encryption-key",
        Some(&env.writer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn earner_metadata_is_owner_only() {
    let env = setup();
    let (status, _) = send_json(
        &env.app,
        Method::GET,
        "/api/settings/earner-secrets",
        Some(&env.writer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn collector_login_wait_is_atomic() {
    let env = setup();
    let payload = oracle()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|r| r["path"] == "/api/import/apply" && r["status"] == 200)
        .unwrap()["body"]
        .clone();
    env.store.with_connection(|db| {
        db.execute_batch(
            "DELETE FROM deployments WHERE slug='honeygain';
    CREATE TRIGGER deny_wait BEFORE INSERT ON config WHEN NEW.key='_import_waiting:honeygain'
    BEGIN SELECT RAISE(ABORT,'write failed');END;",
        )
        .unwrap()
    });
    let apply = || {
        send_json(
            &env.app,
            Method::POST,
            "/api/import/apply",
            Some(&env.owner_cookie),
            None,
            Some(payload.clone()),
        )
    };
    let (code, body) = apply().await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.to_string().contains("sample-value"));
    let config = env.store.get_all_config().unwrap();
    assert!(!config.contains_key("honeygain_email") && !config.contains_key("honeygain_password"));
    env.store
        .with_connection(|db| db.execute_batch("DROP TRIGGER deny_wait").unwrap());
    assert_eq!(apply().await.0, StatusCode::OK);
    assert!(
        env.store
            .import_waiting_slugs()
            .unwrap()
            .contains("honeygain")
    );
}

#[tokio::test]
async fn changed_copy_cannot_be_removed_even_with_a_password() {
    let env = setup();
    let path = &env.store.resolved_key().unwrap().data_key_path;
    let other = FernetKey::generate().unwrap();
    std::fs::write(path, other.as_base64()).unwrap();
    let (code, response) = send_json(
        &env.app,
        Method::POST,
        "/api/settings/encryption-key/remove-data-copy",
        Some(&env.owner_cookie),
        None,
        Some(json!({"step_up_password":test_owner_pw()})),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(!response.to_string().contains(other.as_base64()));
    assert!(std::fs::read_to_string(path).unwrap() == other.as_base64());
    assert_eq!(snapshot(&env.store)["audit_events"], json!([]));
}

#[tokio::test]
async fn failed_claim_read_is_not_an_empty_panel() {
    let env = setup();
    env.store
        .with_connection(|db| db.execute_batch("DROP TABLE claim_state").unwrap());
    let (code, response) = send_json(
        &env.app,
        Method::GET,
        "/api/claims",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response, json!({"detail":"Could not check"}));
    let (code, _) = send_json(
        &env.app,
        Method::GET,
        "/api/claims/honeygain/log",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn step_up_lockout_covers_both_key_actions() {
    let env = setup();
    let reveal = "/api/settings/encryption-key/reveal";
    let remove = "/api/settings/encryption-key/remove-data-copy";
    for attempt in 0..7 {
        let password = if attempt == 6 {
            test_owner_pw()
        } else {
            format!("incorrect-{attempt}")
        };
        let (code, response) = send_json(
            &env.app,
            Method::POST,
            if attempt % 2 == 0 { reveal } else { remove },
            Some(&env.owner_cookie),
            None,
            Some(json!({"step_up_password":password})),
        )
        .await;
        if attempt < 5 {
            assert_eq!(code, StatusCode::FORBIDDEN);
            assert_eq!(response["detail"]["error"], "step_up_failed");
        } else {
            assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                response["detail"],
                "Too many login attempts. Try again in a few minutes."
            );
        }
        assert!(response.get("key").is_none());
    }
    let rows = &snapshot(&env.store)["audit_events"];
    assert_eq!(rows.as_array().unwrap().len(), 5);
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|row| row["outcome"] == "failed" && row["detail"] == "wrong password")
    );
    assert!(env.store.resolved_key().unwrap().data_key_path.exists());
}

#[tokio::test]
async fn proxy_view_never_echoes_tunnel_credentials() {
    let env = setup();
    let canary = test_owner_pw();
    let def = json!({
        "kind":"wireguard","name":"València ☁️","wg_config":canary,
        "wg":{"peer":"áéíóúñçΔsecret","private_key":canary,"mtu":1400},
        "cap_gb":0.001,"cap_threshold_pct":80
    });
    let encrypted = env.store.fernet().encrypt_value(&def.to_string()).unwrap();
    env.store
        .with_connection(|db| {
            db.execute(
                "UPDATE proxies SET definition_encrypted=? WHERE id=1",
                [encrypted],
            )
        })
        .unwrap();
    let (code, body) = send_json(
        &env.app,
        Method::GET,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(!body.to_string().contains(&canary));
    let proxy = &body["proxies"][0];
    assert_eq!(proxy["secrets"]["wg_config"], true);
    assert_eq!(proxy["wg"], json!({"peer":"áéíóúñçΔ","mtu":1400}));
    assert_eq!(proxy["cap"]["cap_bytes"], 1000000);
    assert_eq!(proxy["cap"]["threshold_pct"], 80);
}

#[tokio::test]
async fn open_claim_persists_while_adapter_is_busy() {
    let env = setup();
    let owner = Some(env.owner_cookie.as_str());
    let resume = send_json(
        &env.app,
        Method::POST,
        "/api/claims/mysterium/resume",
        owner,
        None,
        None,
    )
    .await;
    assert_eq!(resume.0, StatusCode::OK);
    env.fake.block.store(true, Ordering::SeqCst);
    let adapter = send_json(
        &env.app,
        Method::POST,
        "/api/claims/mysterium/check",
        owner,
        None,
        None,
    );
    let concurrent = async {
        env.fake.started.notified().await;
        let open = || {
            send_json(
                &env.app,
                Method::POST,
                "/api/claims/honeygain/claim",
                Some(&env.writer_cookie),
                None,
                None,
            )
        };
        let fixtures = oracle();
        let expected = fixtures["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["path"] == "/api/claims/honeygain/claim")
            .unwrap();
        let mut after = snapshot(&env.store);
        let (status, result) = open().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result, expected["response"]);
        after["claim_log"] = expected["changes"]["claim_log"].clone();
        assert_eq!(snapshot(&env.store), after);
        env.store.with_connection(|db| {
            db.execute_batch(
                "CREATE TRIGGER deny_open BEFORE INSERT ON claim_log WHEN NEW.result='opened'
             BEGIN SELECT RAISE(ABORT,'write failed'); END;",
            )
            .unwrap()
        });
        let (status, body) = open().await;
        assert_eq!(json!(status.as_u16()), fixtures["failed_open"]["status"]);
        assert_eq!(body, fixtures["failed_open"]["response"]);
        assert_eq!(snapshot(&env.store), after);
        env.store.with_connection(|db| {
            db.execute_batch(
                "DROP TRIGGER deny_open;
             CREATE TRIGGER ignore_open BEFORE INSERT ON claim_log WHEN NEW.result='opened'
             BEGIN SELECT RAISE(IGNORE); END;",
            )
            .unwrap()
        });
        assert_eq!(open().await.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(snapshot(&env.store), after);
        env.fake.release.notify_one();
    };
    let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(adapter, concurrent)
    })
    .await
    .expect("manual claim must not wait for the adapter");
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(env.fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unknown_public_ip_never_reaches_an_outside_client() {
    for mode in ["local", "online"] {
        let env = setup_mode(mode, true);
        // One address belongs only to a phone. The other has never appeared in the fleet.
        let oracle = oracle();
        let cases = oracle["unknown"][mode].as_array().unwrap();
        assert_eq!(cases.len(), 2);
        for case in cases {
            let before = snapshot(&env.store);
            let (status, body) = send_json(
                &env.app,
                Method::POST,
                case["path"].as_str().unwrap(),
                Some(&env.owner_cookie),
                None,
                Some(case["body"].clone()),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{mode} {}", case["body"]);
            assert_eq!(json!(status.as_u16()), case["status"]);
            assert_eq!(body, case["response"]);
            assert_eq!(snapshot(&env.store), before);
        }
        tokio::task::yield_now().await;
        assert_eq!(env.fake.lookups.load(Ordering::SeqCst), 0);
        assert!(!env._dir.path().join("ipq-cache.sqlite").exists());
    }
}

#[tokio::test]
async fn missing_reward_login_is_fallible() {
    for config in incomplete_logins() {
        assert!(matches!(
            Live::default().reward("mysterium", &config, false).await,
            Err(Failure::Unavailable)
        ));
    }
}

#[tokio::test]
async fn missing_node_login_is_fallible() {
    for config in incomplete_logins() {
        assert!(matches!(
            Live::default().nodes("mysterium", &config).await,
            Err(Failure::Unavailable)
        ));
    }
}

/// The provider's list has no lifetime. The node that a worker read shows its own one.
#[tokio::test]
async fn the_lifetime_of_the_node_itself_wins_over_the_list_of_the_provider() {
    let env = setup();
    let row = |id: &str, amount: Value| {
        json!({"identity": id, "earnings_myst": 1.75, "lifetime_myst": amount,
            "lifetime_settled_myst": amount, "lifetime_unsettled_myst": amount})
    };
    let unread = row("0xa2", json!(null));
    *env.fake.listed.lock().unwrap() = Some(vec![
        row("0xAA", json!(null)),
        row("0xa1", json!(0.0)),
        unread.clone(),
    ]);
    let own = |id: &str| json!({"node": id, "balance": 3.25, "lifetime": 13.25});
    env.store
        .record_node_figures("mysterium", &[own("0xaa"), own("0xa1")], "MYST")
        .unwrap();
    let path = "/api/services/mysterium/per-node-earnings";
    let owner = Some(env.owner_cookie.as_str());
    let (status, body) = send_json(&env.app, Method::GET, path, owner, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let read = |id: &str| {
        json!({"identity": id, "earnings_myst": 1.75, "lifetime_myst": 13.25,
            "lifetime_settled_myst": 10.0, "lifetime_unsettled_myst": 3.25})
    };
    assert_eq!(body, json!([read("0xAA"), read("0xa1"), unread]));
}

fn incomplete_logins() -> [Config; 3] {
    [
        Config::new(),
        Config::from([("mysterium_email".into(), "owner@example.invalid".into())]),
        Config::from([("mysterium_password".into(), test_owner_pw())]),
    ]
}

#[tokio::test]
async fn unsupported_provider_cannot_borrow_another_login() {
    let config = Config::from([
        ("mysterium_email".into(), "owner@example.invalid".into()),
        ("mysterium_password".into(), test_owner_pw()),
    ]);
    assert!(matches!(
        Live::default().nodes("honeygain", &config).await,
        Err(Failure::Unavailable)
    ));
    assert!(matches!(
        Live::default().reward("honeygain", &config, true).await,
        Err(Failure::Unavailable)
    ));
}

#[tokio::test]
async fn failed_provider_resolution_is_an_error_without_writes() {
    let env = setup();
    let owner = Some(env.owner_cookie.as_str());
    assert_eq!(
        send_json(
            &env.app,
            Method::POST,
            "/api/claims/mysterium/resume",
            owner,
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    env.fake.unavailable.store(true, Ordering::SeqCst);
    let before = snapshot(&env.store);
    for (method, path) in [
        (Method::GET, "/api/services/mysterium/per-node-earnings"),
        (Method::POST, "/api/claims/mysterium/check"),
        (Method::POST, "/api/claims/mysterium/claim"),
    ] {
        let (status, body) = send_json(&env.app, method, path, owner, None, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert!(!body.to_string().contains(&test_owner_pw()));
        assert_eq!(snapshot(&env.store), before);
    }
}

/// Start from pristine 3.x data for each fault. Compare every request's full
/// response and logical database delta, including any revocation of consent.
async fn replay_recovery(name: &str) {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/s6a2_recovery.json")).unwrap();
    let scenario = &fixture["scenarios"][name];
    let cache = scenario["cache_sql"].as_str().unwrap();
    let env = setup_login(
        if cache.is_empty() { "local" } else { "online" },
        true,
        name != "no_login",
    );
    env.store
        .with_connection(|db| db.execute_batch(scenario["sql"].as_str().unwrap()).unwrap());
    if !cache.is_empty() {
        let db = rusqlite::Connection::open(env._dir.path().join("ipq-cache.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE answers(ip TEXT, source TEXT, data TEXT, at REAL, ok INTEGER, fails INTEGER, next_at REAL, PRIMARY KEY(ip,source));
             CREATE TABLE budget(source TEXT PRIMARY KEY, day TEXT, used INTEGER, paused_until REAL);"
        ).unwrap();
        db.execute_batch(cache).unwrap();
    }
    let mut errors = vec![];
    for index in scenario["requests"].as_array().unwrap() {
        let case = &fixture["traces"][index.as_u64().unwrap() as usize];
        let path = case["path"].as_str().unwrap();
        let before = snapshot(&env.store);
        let (status, mut response) = send_json(
            &env.app,
            case["method"].as_str().unwrap().parse().unwrap(),
            path,
            Some(&env.owner_cookie),
            None,
            (!case["body"].is_null()).then(|| case["body"].clone()),
        )
        .await;
        normalize_earner_secrets_for_3x_oracle(path, &mut response, &case["response"]);
        let mut changes = snapshot(&env.store);
        changes
            .as_object_mut()
            .unwrap()
            .retain(|k, v| before[k] != *v);
        assert!(!response.to_string().contains("enc:unreadable"));
        assert_eq!(case["status"], 200);
        if matches!(name, "target" | "broken_draft") && path == "/api/import/apply" {
            // The Python trace shows the unreadable data being replaced.
            assert!(case["changes"]["import_drafts"].is_array());
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(changes, json!({}));
            continue;
        }
        if name == "timezone_sql" && path == "/api/obligations" {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(changes, json!({}));
            continue;
        }
        let mut diffs = vec![];
        compare("response", &response, &case["response"], &mut diffs);
        compare("changes", &changes, &case["changes"], &mut diffs);
        if status != StatusCode::OK || !diffs.is_empty() {
            errors.push(format!("{name} {path} {status} {diffs:?}"));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    assert_eq!(
        env.fake.node_calls.load(Ordering::SeqCst),
        usize::from(name == "unrelated")
    );
    assert_eq!(env.fake.lookups.load(Ordering::SeqCst), 0);
}

macro_rules! recovery_tests {
    ($($name:ident),+ $(,)?) => {
        $(#[tokio::test]
        async fn $name() {
            super::replay_recovery(stringify!($name)).await;
        })+
    };
}

mod recovery {
    recovery_tests!(
        no_login,
        bad_login,
        no_collector,
        no_breakdown,
        unrelated,
        draft,
        target,
        partial,
        broken_draft,
        other_key,
        system_info,
        containers,
        apps,
        absent,
        uncertain_apps,
        uncertain_system_info,
        uncertain_containers,
        proxy,
        state,
        ack,
        cache,
        no_timezone,
        timezone_sql,
    );
}

#[tokio::test]
async fn failed_queries_do_not_become_empty_lists() {
    let env = setup();
    for (table, path) in [
        ("proxied_copies", "/api/proxies"),
        ("proxies", "/api/ip-scores"),
        ("workers", "/api/fleet/egress-groups"),
        ("workers", "/api/settings/earner-secrets"),
        ("config", "/api/ip-checks"),
    ] {
        env.store.with_connection(|db| {
            db.execute_batch(&format!(
                "SAVEPOINT damaged; ALTER TABLE {table} RENAME TO broken"
            ))
            .unwrap()
        });
        let (status, _) = send_json(
            &env.app,
            Method::GET,
            path,
            Some(&env.owner_cookie),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        env.store.with_connection(|db| {
            db.execute_batch("ROLLBACK TO damaged; RELEASE damaged")
                .unwrap()
        });
    }
}

#[tokio::test]
async fn recheck_import_login_after_draft_commit() {
    let env = setup();
    // Simulate a Settings write between the two independent commits.
    env.store.with_connection(|db| {
        db.execute_batch(
            "CREATE TRIGGER changed AFTER INSERT ON import_drafts WHEN NEW.slug='honeygain'
         BEGIN INSERT INTO config(key,value) VALUES('honeygain_password','enc:unreadable'); END;",
        )
        .unwrap()
    });
    let traces = oracle();
    let payload = traces["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == "/api/import/apply" && c["status"] == 200)
        .unwrap()["body"]
        .clone();
    let (status, result) = send_json(
        &env.app,
        Method::POST,
        "/api/import/apply",
        Some(&env.owner_cookie),
        None,
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!result.to_string().contains("enc:unreadable"));
    env.store.with_connection(|db| {
        let preserved: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM config WHERE key='honeygain_password' AND value='enc:unreadable')
             AND NOT EXISTS(SELECT 1 FROM config WHERE key='honeygain_email')
             AND EXISTS(SELECT 1 FROM import_drafts WHERE slug='honeygain')", [], |r| r.get(0)).unwrap();
        assert!(preserved);
    });
}

/// S6a-2 review finding #1: 6 routes validate typed body/query parameters
/// before the role guard runs (3.x `s6a2_validation.json`: 6 routes x 9 roles
/// = 54 probes -> 422), while valid input from refused callers still gets
/// 401/403 with zero DB changes.
#[tokio::test]
async fn finding_1_validation_before_auth_matches_3x() {
    let env = setup();
    let probes: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/s6a2_validation.json")).unwrap();
    assert_eq!(probes.len(), 6);
    let metrics_bearer = format!("Bearer met-s6a2-{}", "d".repeat(12));
    let invalid_bearer = format!("Bearer bad-s6a2-{}", "x".repeat(12));
    let before = snapshot(&env.store);
    for probe in &probes {
        let method = Method::from_bytes(probe["method"].as_str().unwrap().as_bytes()).unwrap();
        let path = probe["path"].as_str().unwrap();
        let body = (!probe["body"].is_null()).then(|| probe["body"].clone());
        let statuses = probe["statuses"].as_object().unwrap();
        assert_eq!(statuses.len(), 9);
        for (role, expected) in statuses {
            let (cookie, auth) = match role.as_str() {
                "anonymous" => (None, None),
                "owner" => (Some(env.owner_cookie.as_str()), None),
                "writer" => (Some(env.writer_cookie.as_str()), None),
                "viewer" => (Some(env.viewer_cookie.as_str()), None),
                "reader" => (None, Some(env.reader.as_str())),
                "admin" => (None, Some(env.admin_bearer.as_str())),
                "fleet" => (None, Some(env.fleet.as_str())),
                "metrics" => (None, Some(metrics_bearer.as_str())),
                "invalid" => (None, Some(invalid_bearer.as_str())),
                other => panic!("unexpected role {other}"),
            };
            let (status, _) =
                send_json(&env.app, method.clone(), path, cookie, auth, body.clone()).await;
            assert_eq!(
                status.as_u16(),
                expected.as_u64().unwrap() as u16,
                "{method} {path} as {role}"
            );
        }
    }
    assert_eq!(snapshot(&env.store), before, "validation probes mutated DB");

    // Valid inputs from refused callers must still be denied without side effects.
    for (method, path, body, role, expected) in [
        (
            Method::POST,
            "/api/ip-scores/refresh",
            Some(json!({"ip": "8.8.8.8"})),
            "anonymous",
            StatusCode::UNAUTHORIZED,
        ),
        (
            Method::POST,
            "/api/ip-scores/refresh",
            Some(json!({"ip": "8.8.8.8"})),
            "writer",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::POST,
            "/api/obligations/honeygain/cash-out",
            Some(json!({"action": "done"})),
            "viewer",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::POST,
            "/api/claims/honeygain/mark",
            Some(json!({"result": "claimed"})),
            "viewer",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::PUT,
            "/api/claims/honeygain/auto",
            Some(json!({"enabled": true})),
            "writer",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/api/claims/honeygain/log?limit=10",
            None,
            "anonymous",
            StatusCode::UNAUTHORIZED,
        ),
        (
            Method::GET,
            "/api/fleet/egress-groups?check_ip_quality=false",
            None,
            "reader",
            StatusCode::FORBIDDEN,
        ),
    ] {
        let (cookie, auth) = match role {
            "anonymous" => (None, None),
            "writer" => (Some(env.writer_cookie.as_str()), None),
            "viewer" => (Some(env.viewer_cookie.as_str()), None),
            "reader" => (None, Some(env.reader.as_str())),
            _ => unreachable!(),
        };
        let (status, _) = send_json(&env.app, method.clone(), path, cookie, auth, body).await;
        assert_eq!(status, expected, "valid {method} {path} as {role}");
    }
    assert_eq!(
        snapshot(&env.store),
        before,
        "denied valid calls mutated DB"
    );
}

#[tokio::test]
async fn major1_live_download_uses_ring_and_webpki_roots() {
    use cashpilot_server::outside::{
        Client, Live, download_client, download_roots, download_with_roots,
    };
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

    // 1. Embedded webpki-roots are populated even without system ca-certificates,
    //    and the real production client builds without a global provider.
    let default_roots = download_roots();
    assert!(
        !default_roots.is_empty(),
        "default embedded webpki-roots must not be empty"
    );
    download_client(true).expect("production download client should build");

    // 2. Live::download runs the real production builder end-to-end.
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let http_server = tokio::spawn(async move {
        let (mut stream, _) = http_listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf).await;
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
    });
    let body = Live::default()
        .download(&format!("http://{http_addr}/table.tsv"))
        .await
        .expect("Live::download should succeed over local HTTP");
    assert_eq!(body, b"ok");
    http_server.await.unwrap();

    // 3. Real TLS handshake against a local HTTPS server using a test CA root.
    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let mut leaf_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
    leaf_params.is_ca = rcgen::IsCa::NoCa;
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    #[allow(deprecated)]
    let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![
            CertificateDer::from(leaf_cert.der().to_vec()),
            CertificateDer::from(ca_cert.der().to_vec()),
        ],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));

    let tls_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_addr = tls_listener.local_addr().unwrap();
    let tls_server = tokio::spawn(async move {
        let (tcp, _) = tls_listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = tls.read(&mut buf).await;
        let _ = tls
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ntls-ok")
            .await;
        let _ = tls.shutdown().await;
    });

    let mut roots = download_roots();
    roots
        .add(CertificateDer::from(ca_cert.der().to_vec()))
        .unwrap();
    let tls_body = download_with_roots(&format!("https://{tls_addr}/table.tsv"), roots)
        .await
        .expect("HTTPS handshake with test root should succeed");
    assert_eq!(tls_body, b"tls-ok");
    tls_server.await.unwrap();
}

#[tokio::test]
async fn major1_all_live_outbound_clients_build_and_connect() {
    use cashpilot_collectors_live::EndpointOverrides;
    use cashpilot_server::outside::{Client, Live};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Mock HTTP server that returns 401 JSON for Mysterium login so Live::reward
    // (check & claim) and Live::nodes build and execute their real HttpClient
    // without touching the public network.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                )
                .await;
        }
    });

    let live = Live::with_endpoints(
        EndpointOverrides::new().with_base("mysterium", format!("http://{addr}")),
    );
    let mut cfg = BTreeMap::new();
    cfg.insert(
        "mysterium_email".to_owned(),
        "owner@example.invalid".to_owned(),
    );
    cfg.insert(
        "mysterium_password".to_owned(),
        format!("{}-{}", "fixture", "pass"),
    );

    let check = live
        .reward("mysterium", &cfg, true)
        .await
        .expect("Live::reward(check) should build HttpClient and talk to mock");
    assert_eq!(check.result.as_str(), "auth");

    let claim = live
        .reward("mysterium", &cfg, false)
        .await
        .expect("Live::reward(claim) should build HttpClient and talk to mock");
    assert_eq!(claim.result.as_str(), "auth");

    let nodes = live
        .nodes("mysterium", &cfg)
        .await
        .expect("Live::nodes should build HttpClient and talk to mock");
    assert!(nodes.is_empty());
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) >= 3,
        "expected Live::reward(check/claim) and Live::nodes to connect"
    );

    // Live::lookup builds its real HttpClient and rejects non-HTTPS custom URLs,
    // and fails cleanly (without panicking) against a closed local HTTPS port.
    assert!(
        live.lookup("custom_url", "8.8.8.8", "http://127.0.0.1:9/{ip}")
            .await
            .is_err()
    );
    // Nothing listens on port 1, and no test gets it.
    assert!(
        live.lookup("custom_url", "8.8.8.8", "https://127.0.0.1:1/{ip}")
            .await
            .is_err()
    );

    server.abort();
}

#[tokio::test]
async fn major2_claim_disconnect_still_records_log_and_audit() {
    use tokio::io::AsyncWriteExt;

    let env = setup();
    assert_eq!(
        send_json(
            &env.app,
            Method::POST,
            "/api/claims/mysterium/resume",
            Some(env.owner_cookie.as_str()),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let count_log = |store: &ServerStore| -> i64 {
        store
            .with_connection(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM claim_log WHERE slug=?1",
                    ["mysterium"],
                    |r| r.get(0),
                )
            })
            .unwrap()
    };
    let count_audit = |store: &ServerStore| -> i64 {
        store
            .with_connection(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM audit_events WHERE action=?1 AND target=?2",
                    ["reward_claim", "mysterium"],
                    |r| r.get(0),
                )
            })
            .unwrap()
    };
    let log_before = count_log(&env.store);
    let audit_before = count_audit(&env.store);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = env.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    env.fake.block.store(true, Ordering::SeqCst);
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST /api/claims/mysterium/claim HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {}\r\nContent-Length: 0\r\n\r\n",
        env.owner_cookie
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    // Wait until the provider call is in flight, then drop the client socket.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        env.fake.started.notified(),
    )
    .await
    .expect("provider call should start");
    drop(stream);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Release the provider response and give the server task time to commit.
    env.fake.release.notify_one();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if count_audit(&env.store) > audit_before || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    assert_eq!(
        env.fake.calls.load(Ordering::SeqCst),
        1,
        "exactly one provider call"
    );
    assert_eq!(
        count_log(&env.store) - log_before,
        1,
        "claim_log row must survive client disconnect"
    );
    assert_eq!(
        count_audit(&env.store) - audit_before,
        1,
        "audit_events row must survive client disconnect"
    );

    server.abort();
}

#[tokio::test]
async fn major3_s6a2_routes_honor_request_language_en_and_es() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/s6a2_i18n_oracle.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 33);

    let env = setup_mode("local", false);
    let pw = test_owner_pw();

    for (idx, case) in cases.iter().enumerate() {
        let method = Method::from_bytes(case["method"].as_str().unwrap().as_bytes()).unwrap();
        let path = case["path"].as_str().unwrap();
        let role = case["role"].as_str().unwrap();
        let body = if case["body"].is_null() {
            None
        } else {
            let s = case["body"].to_string().replace("$password", &pw);
            Some(serde_json::from_str::<Value>(&s).unwrap())
        };

        // Interleave en, cookie cp-lang=es, and Accept-Language: es on the same
        // live router to verify language is strictly per-request (never global).
        for (mode, expected_key) in [("en", "en"), ("cookie_es", "es"), ("header_es", "es")] {
            let mut b = Request::builder()
                .method(method.clone())
                .uri(path)
                .header(header::HOST, "localhost:8080");
            let mut cookies = Vec::new();
            match role {
                "owner" => cookies.push(env.owner_cookie.as_str()),
                "writer" => cookies.push(env.writer_cookie.as_str()),
                "viewer" => cookies.push(env.viewer_cookie.as_str()),
                "admin" => b = b.header(header::AUTHORIZATION, env.admin_bearer.as_str()),
                "reader" => b = b.header(header::AUTHORIZATION, env.reader.as_str()),
                other => panic!("unexpected role {other}"),
            }
            if mode == "cookie_es" {
                cookies.push("cp-lang=es");
            } else if mode == "header_es" {
                b = b.header(header::ACCEPT_LANGUAGE, "es");
            }
            if !cookies.is_empty() {
                b = b.header(header::COOKIE, cookies.join("; "));
                if matches!(
                    method,
                    Method::POST | Method::PUT | Method::PATCH | Method::DELETE
                ) {
                    b = b.header(header::ORIGIN, "http://localhost:8080");
                }
            }
            let req = if let Some(val) = &body {
                b.header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(val).unwrap()))
                    .unwrap()
            } else {
                b.body(Body::empty()).unwrap()
            };
            let resp = env.app.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
            let raw_text = String::from_utf8_lossy(&bytes).into_owned();
            let mut actual: Value =
                serde_json::from_str(&raw_text).unwrap_or(Value::String(raw_text));
            // Compare the parsed path: in the raw JSON text a Windows path is escaped.
            if let Some(file) = actual.get("data_file").and_then(Value::as_str) {
                assert_eq!(
                    std::path::Path::new(file),
                    env.store.resolved_key().unwrap().data_key_path,
                    "case {idx} ({mode}) {method} {path} ({role}) data_file"
                );
                actual["data_file"] = json!("$data/.fernet_key");
            }
            let expected = &case[expected_key];
            normalize_earner_secrets_for_3x_oracle(path, &mut actual, &expected["body"]);
            assert_eq!(
                status.as_u16(),
                expected["status"].as_u64().unwrap() as u16,
                "case {idx} ({mode}) {method} {path} ({role}) status"
            );
            assert_eq!(
                actual, expected["body"],
                "case {idx} ({mode}) {method} {path} ({role}) body"
            );
        }
    }
}

#[tokio::test]
async fn minor1_and_2_pycompat_body_limit_and_parsing_on_four_routes() {
    let env = setup();

    // MINOR 1: Body > 2 MiB is bounded at 2 MiB on all 4 routes (413 for owner,
    // 401 after bounded stop for anonymous).
    let big = vec![b'a'; 2 * 1024 * 1024 + 64];
    for (method, path) in [
        (Method::POST, "/api/ip-scores/refresh"),
        (Method::POST, "/api/claims/honeygain/mark"),
        (Method::PUT, "/api/claims/honeygain/auto"),
        (Method::POST, "/api/obligations/honeygain/cash-out"),
    ] {
        let req_owner = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "localhost:8080")
            .header(header::COOKIE, env.owner_cookie.as_str())
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(big.clone()))
            .unwrap();
        let resp_owner = env.app.clone().oneshot(req_owner).await.unwrap();
        assert_eq!(
            resp_owner.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{method} {path} owner >2MiB"
        );

        let req_anon = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "localhost:8080")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(big.clone()))
            .unwrap();
        let resp_anon = env.app.clone().oneshot(req_anon).await.unwrap();
        assert_eq!(
            resp_anon.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path} anon >2MiB"
        );
    }

    // MINOR 2: Invalid UTF-8 -> 400 (not 422), missing Content-Type -> 422 (not executed),
    // and UTF-8 BOM + NaN + 400-digit numbers are parsed as 3.x Python json.loads does.
    for (method, path) in [
        (Method::POST, "/api/ip-scores/refresh"),
        (Method::POST, "/api/claims/honeygain/mark"),
        (Method::PUT, "/api/claims/honeygain/auto"),
        (Method::POST, "/api/obligations/honeygain/cash-out"),
    ] {
        // Invalid UTF-8 with application/json -> 400
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "localhost:8080")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(vec![0x80, 0x81, 0x82]))
            .unwrap();
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{method} {path} invalid UTF-8"
        );

        // Missing Content-Type even with valid JSON -> 422
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "localhost:8080")
            .header(header::COOKIE, env.owner_cookie.as_str())
            .header(header::ORIGIN, "http://localhost:8080")
            .body(Body::from(
                r#"{"ip":"8.8.8.8","result":"claimed","enabled":false,"action":"done"}"#,
            ))
            .unwrap();
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path} missing Content-Type"
        );
    }

    // UTF-8 BOM + NaN + 400-digit extra field accepted by pycompat::json_body (reaches auth 401/handler).
    let huge_num = "9".repeat(400);
    let mut bom_body = vec![0xef, 0xbb, 0xbf];
    bom_body
        .extend_from_slice(format!(r#"{{"ip":"8.8.8.8","x":NaN,"big":{huge_num}}}"#).as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/ip-scores/refresh")
        .header(header::HOST, "localhost:8080")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(bom_body))
        .unwrap();
    let resp = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "BOM+NaN+400-digit JSON should parse and reach auth"
    );
}

#[tokio::test]
async fn minor3_and_4_s6a1_validation_before_auth_and_identity_422() {
    let env = setup();

    // MINOR 3: Anonymous caller with invalid input gets 422 on all 9 S6a-1 routes.
    for (method, path, body) in [
        (
            Method::GET,
            "/api/services/honeygain/preflight?worker_id=bad",
            None,
        ),
        (Method::GET, "/api/usage?days=bad", None),
        (
            Method::GET,
            "/api/identities/reuse/honeygain?worker_id=bad",
            None,
        ),
        (Method::GET, "/api/activity/summary?days=bad", None),
        (Method::GET, "/api/activity/container?worker_id=bad", None),
        (Method::GET, "/api/workers/bad/secure-vm/commands", None),
        (
            Method::POST,
            "/api/workers/bad/runtime-choice",
            Some(json!({"choice": null})),
        ),
        (Method::POST, "/api/identities/abc/reveal", None),
        (Method::DELETE, "/api/identities/abc", None),
    ] {
        let (status, _) = send_json(&env.app, method.clone(), path, None, None, body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "anon {method} {path}"
        );
    }

    // MINOR 4: Owner caller gets 422 (not 400) for non-numeric identity id.
    for (method, path) in [
        (Method::POST, "/api/identities/abc/reveal"),
        (Method::DELETE, "/api/identities/abc"),
    ] {
        let (status, _) = send_json(
            &env.app,
            method.clone(),
            path,
            Some(env.owner_cookie.as_str()),
            None,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "owner {method} {path}"
        );
    }
}

#[tokio::test]
async fn minor5_claims_and_obligations_reads_do_not_wait_for_provider_call() {
    let env = setup();
    assert_eq!(
        send_json(
            &env.app,
            Method::POST,
            "/api/claims/mysterium/resume",
            Some(env.owner_cookie.as_str()),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );

    env.fake.block.store(true, Ordering::SeqCst);
    let app_claim = env.app.clone();
    let cookie_claim = env.owner_cookie.clone();
    let claim_task = tokio::spawn(async move {
        send_json(
            &app_claim,
            Method::POST,
            "/api/claims/mysterium/claim",
            Some(cookie_claim.as_str()),
            None,
            None,
        )
        .await
    });

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        env.fake.started.notified(),
    )
    .await
    .expect("provider call should start");

    // While the provider call is blocked, GET /api/claims and GET /api/obligations
    // must answer immediately without waiting for ctx.lock.
    for path in ["/api/claims", "/api/obligations"] {
        let (status, _) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            send_json(
                &env.app,
                Method::GET,
                path,
                Some(env.owner_cookie.as_str()),
                None,
                None,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{path} blocked while provider call was in flight"));
        assert_eq!(status, StatusCode::OK, "{path} during in-flight claim");
    }

    env.fake.release.notify_one();
    let (status, _) = claim_task.await.unwrap();
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn minor6_rejected_credential_alert_forces_likely_expired_and_suppresses_reminder() {
    let env = setup();
    // Refresh bytelixir credential timestamp so it is fresh before any rejected alert.
    env.store
        .with_connection(|db| {
            db.execute(
                "UPDATE config SET updated_at = '2026-12-26 13:10:00' WHERE key = 'bytelixir_session_cookie'",
                [],
            )
        })
        .unwrap();
    let (pre_status, pre_health) = send_json(
        &env.app,
        Method::GET,
        "/api/credentials/health",
        Some(env.owner_cookie.as_str()),
        None,
        None,
    )
    .await;
    assert_eq!(pre_status, StatusCode::OK);
    let pre_rows: Vec<&Value> = pre_health
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["service"] == "bytelixir")
        .collect();
    assert!(
        !pre_rows.is_empty(),
        "expected bytelixir credential health row"
    );
    for row in pre_rows {
        assert_eq!(
            row["status"], "fresh",
            "bytelixir credential must start fresh before the rejected alert"
        );
    }
    // Insert an active collector/auth alert for bytelixir into the alerts table.
    env.store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO alerts(kind, subject, message, category, created_at)
                 VALUES('collector', 'bytelixir', 'Authentication failed', 'auth', '2026-12-26 12:00:00')",
                [],
            )
        })
        .unwrap();

    let (status, health) = send_json(
        &env.app,
        Method::GET,
        "/api/credentials/health",
        Some(env.owner_cookie.as_str()),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hg_rows: Vec<&Value> = health
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["service"] == "bytelixir")
        .collect();
    assert!(
        !hg_rows.is_empty(),
        "expected bytelixir credential health row"
    );
    for row in hg_rows {
        assert_eq!(
            row["status"], "likely_expired",
            "rejected alert must force likely_expired"
        );
    }
    let (ob_status, obligations) = send_json(
        &env.app,
        Method::GET,
        "/api/obligations",
        Some(env.owner_cookie.as_str()),
        None,
        None,
    )
    .await;
    assert_eq!(ob_status, StatusCode::OK);
    let hg_cred_reminders: Vec<&Value> = obligations["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["slug"] == "bytelixir" && r["kind"] == "credential")
        .collect();
    assert!(
        hg_cred_reminders.is_empty(),
        "rejected alert must suppress duplicate credential reminder"
    );
}

#[tokio::test]
async fn minor8_egress_groups_refused_caller_in_online_mode_starts_zero_lookups() {
    let env = setup_mode("online", true);
    let (anon_status, _) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/egress-groups?check_ip_quality=true",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(anon_status, StatusCode::UNAUTHORIZED);

    let (reader_status, _) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/egress-groups?check_ip_quality=true",
        None,
        Some(env.reader.as_str()),
        None,
    )
    .await;
    assert_eq!(reader_status, StatusCode::FORBIDDEN);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        env.fake.lookups.load(Ordering::SeqCst),
        0,
        "refused caller must not trigger outbound IP lookups"
    );
    // Confirm the same online fixture genuinely starts lookups for an authorized caller.
    let (owner_status, _) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/egress-groups?check_ip_quality=true",
        Some(env.owner_cookie.as_str()),
        None,
        None,
    )
    .await;
    assert_eq!(owner_status, StatusCode::OK);
    for _ in 0..50 {
        if env.fake.lookups.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        env.fake.lookups.load(Ordering::SeqCst) > 0,
        "authorized caller in online mode must start outbound IP lookups"
    );
}

#[tokio::test]
async fn minor9_live_auto_switch_off_unknown_service_returns_404() {
    let env = setup();
    let (status, body) = send_json(
        &env.app,
        Method::PUT,
        "/api/claims/nope/auto",
        Some(env.owner_cookie.as_str()),
        None,
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["detail"].as_str().is_some_and(|s| !s.is_empty()));
}

fn query_i64(store: &ServerStore, sql: &str) -> i64 {
    store
        .with_connection(|db| db.query_row(sql, [], |r| r.get(0)))
        .unwrap()
}

async fn serve_ephemeral(app: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

async fn serve_ephemeral_notifying(
    app: axum::Router,
) -> (std::net::SocketAddr, Arc<tokio::sync::Notify>) {
    let entered = Arc::new(tokio::sync::Notify::new());
    let notify = Arc::clone(&entered);
    let wrapped = app.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let notify = Arc::clone(&notify);
            async move {
                notify.notify_one();
                next.run(req).await
            }
        },
    ));
    (serve_ephemeral(wrapped).await, entered)
}

async fn send_raw_http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    cookie: &str,
    body: &str,
) -> tokio::net::TcpStream {
    use tokio::io::AsyncWriteExt;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    stream
}

fn gzip_sample_asn() -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    for i in 1..60 {
        for j in 0..20 {
            let line = format!("{i}.{j}.0.0\t{i}.{j}.0.255\t{i}\tUS\tEX\n");
            enc.write_all(line.as_bytes()).unwrap();
        }
    }
    enc.finish().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c1_claim_actions_lock_and_disconnect() {
    use tokio::io::AsyncReadExt;

    // Actions that do NOT wait for claim_lock: answer at once while lock is held,
    // AND still record when the browser disconnects immediately.
    struct Case {
        name: &'static str,
        method: &'static str,
        path: &'static str,
        body: &'static str,
        prep_sql: Option<&'static str>,
        check_sql: &'static str,
    }
    let non_blocking = [
        Case {
            name: "mark claimed",
            method: "POST",
            path: "/api/claims/honeygain/mark",
            body: r#"{"result":"claimed"}"#,
            prep_sql: None,
            check_sql: "SELECT COUNT(*) FROM audit_events WHERE action='reward_claimed'",
        },
        Case {
            name: "mark skipped",
            method: "POST",
            path: "/api/claims/honeygain/mark",
            body: r#"{"result":"skipped"}"#,
            prep_sql: None,
            check_sql: "SELECT COUNT(*) FROM audit_events WHERE action='reward_skipped'",
        },
        Case {
            name: "obligation mute",
            method: "POST",
            path: "/api/obligations/honeygain/*",
            body: r#"{"action":"mute"}"#,
            prep_sql: None,
            check_sql: "SELECT COUNT(*) FROM audit_events WHERE action='obligation_mute'",
        },
        Case {
            name: "resume",
            method: "POST",
            path: "/api/claims/mysterium/resume",
            body: r#"{}"#,
            prep_sql: Some("UPDATE claim_state SET paused='failures' WHERE slug='mysterium'"),
            check_sql: "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_resume'",
        },
        Case {
            name: "auto on",
            method: "PUT",
            path: "/api/claims/mysterium/auto",
            body: r#"{"enabled":true}"#,
            prep_sql: Some("UPDATE claim_state SET auto_enabled=0 WHERE slug='mysterium'"),
            check_sql: "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_on'",
        },
    ];

    for case in &non_blocking {
        for stay in [true, false] {
            let env = setup();
            let (rs, _) = send_json(
                &env.app,
                Method::POST,
                "/api/claims/mysterium/resume",
                Some(&env.owner_cookie),
                None,
                None,
            )
            .await;
            assert_eq!(rs, StatusCode::OK);
            let addr = serve_ephemeral(env.app.clone()).await;

            // Hold claim_lock with a blocked provider call.
            env.fake.block.store(true, Ordering::SeqCst);
            let _claim = send_raw_http(
                addr,
                "POST",
                "/api/claims/mysterium/claim",
                &env.owner_cookie,
                "",
            )
            .await;
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                env.fake.started.notified(),
            )
            .await
            .unwrap();

            if let Some(sql) = case.prep_sql {
                env.store.with_connection(|db| db.execute(sql, [])).unwrap();
            }
            let before = query_i64(&env.store, case.check_sql);
            let mut act =
                send_raw_http(addr, case.method, case.path, &env.owner_cookie, case.body).await;
            if stay {
                let mut buf = [0u8; 256];
                let n = tokio::time::timeout(
                    std::time::Duration::from_millis(1000),
                    act.read(&mut buf),
                )
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "C1: {} must answer at once while claim_lock is held",
                        case.name
                    )
                })
                .unwrap();
                let head = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    head.starts_with("HTTP/1.1 200"),
                    "C1: {} expected 200 while lock held, got {head}",
                    case.name
                );
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                drop(act);
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            let after = query_i64(&env.store, case.check_sql);
            env.fake.release.notify_one();
            assert_eq!(
                after,
                before + 1,
                "C1: {} (stay={stay}) must record its audit row even while lock held",
                case.name
            );
        }
    }

    // auto-off WAITS for claim_lock, and still records when the browser leaves mid-wait.
    let env = setup();
    let (rs, _) = send_json(
        &env.app,
        Method::POST,
        "/api/claims/mysterium/resume",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(rs, StatusCode::OK);
    let addr = serve_ephemeral(env.app.clone()).await;
    env.fake.block.store(true, Ordering::SeqCst);
    let _claim = send_raw_http(
        addr,
        "POST",
        "/api/claims/mysterium/claim",
        &env.owner_cookie,
        "",
    )
    .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        env.fake.started.notified(),
    )
    .await
    .unwrap();

    let mut off = send_raw_http(
        addr,
        "PUT",
        "/api/claims/mysterium/auto",
        &env.owner_cookie,
        r#"{"enabled":false}"#,
    )
    .await;
    let mut buf = [0u8; 64];
    let early = tokio::time::timeout(std::time::Duration::from_millis(250), off.read(&mut buf))
        .await
        .is_ok();
    assert!(
        !early,
        "C1: auto-off must wait for claim_lock while provider call runs"
    );
    // Browser leaves while auto-off is waiting for claim_lock.
    drop(off);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    env.fake.release.notify_one();
    for _ in 0..50 {
        if query_i64(
            &env.store,
            "SELECT 1 - auto_enabled FROM claim_state WHERE slug='mysterium'",
        ) == 1
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        query_i64(
            &env.store,
            "SELECT 1 - auto_enabled FROM claim_state WHERE slug='mysterium'"
        ),
        1,
        "C1: auto-off must survive browser disconnect while waiting for claim_lock"
    );
    assert_eq!(
        query_i64(
            &env.store,
            "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_off' AND outcome='ok'"
        ),
        1,
        "C1: auto-off audit row must be recorded after disconnect"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn c2_concurrent_claims_reads_lapse_once_and_preserve_fresh_yes() {
    // Part 1: 12 concurrent GET /api/claims after a login change, repeated 20 rounds.
    for round in 0..20 {
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute(
                    "UPDATE claim_state SET auto_enabled=1, login_fp='someone-else', enabled_at='2026-12-01T00:00:00Z', paused=NULL WHERE slug='mysterium'",
                    [],
                )
            })
            .unwrap();
        let q_log = "SELECT COUNT(*) FROM claim_log WHERE result='turned_off'";
        let q_aud = "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_off'";
        let (log0, aud0) = (query_i64(&env.store, q_log), query_i64(&env.store, q_aud));
        let barrier = Arc::new(tokio::sync::Barrier::new(12));
        let mut joins = Vec::with_capacity(12);
        for _ in 0..12 {
            let (app, cookie, b) = (env.app.clone(), env.owner_cookie.clone(), barrier.clone());
            joins.push(tokio::spawn(async move {
                b.wait().await;
                send_json(&app, Method::GET, "/api/claims", Some(&cookie), None, None)
                    .await
                    .0
            }));
        }
        for j in joins {
            assert_eq!(j.await.unwrap(), StatusCode::OK);
        }
        assert_eq!(
            query_i64(&env.store, q_log) - log0,
            1,
            "C2 round {round}: expected exactly 1 turned_off row"
        );
        assert_eq!(
            query_i64(&env.store, q_aud) - aud0,
            1,
            "C2 round {round}: expected exactly 1 reward_auto_off audit row"
        );
    }

    // Part 2: a fresh "yes" given after GET /api/claims took its snapshot is never overwritten.
    let env = setup();
    let real_fp: String = env
        .store
        .with_connection(|db| {
            db.query_row(
                "SELECT login_fp FROM claim_state WHERE slug='mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    env.store
        .with_connection(|db| {
            db.execute(
                "UPDATE claim_state SET auto_enabled=1, login_fp='someone-else', enabled_at='2026-12-01T00:00:00Z', paused=NULL WHERE slug='mysterium'",
                [],
            )
        })
        .unwrap();
    let q_log = "SELECT COUNT(*) FROM claim_log WHERE result='turned_off'";
    let q_aud = "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_off'";
    let (log0, aud0) = (query_i64(&env.store, q_log), query_i64(&env.store, q_aud));

    let db_path = env.store.db_path().unwrap().to_path_buf();
    let mut writer = rusqlite::Connection::open(&db_path).unwrap();
    writer
        .busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let tx = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    type BusyGate = (
        Option<std::sync::mpsc::SyncSender<()>>,
        Option<std::sync::mpsc::Receiver<()>>,
    );
    static BUSY_GATE: std::sync::Mutex<Option<BusyGate>> = std::sync::Mutex::new(None);
    struct ClearGate;
    impl Drop for ClearGate {
        fn drop(&mut self) {
            *BUSY_GATE.lock().unwrap() = None;
        }
    }
    fn write_lock_checkpoint(_attempts: i32) -> bool {
        let (tx, rx) = {
            let mut slot = BUSY_GATE.lock().unwrap();
            match slot.as_mut() {
                Some((tx, rx)) => (tx.take(), rx.take()),
                None => (None, None),
            }
        };
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        if let Some(rx) = rx {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
        }
        true
    }
    let (hit_tx, hit_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (go_tx, go_rx) = std::sync::mpsc::sync_channel::<()>(1);
    *BUSY_GATE.lock().unwrap() = Some((Some(hit_tx), Some(go_rx)));
    let _clear_gate = ClearGate;
    env.store
        .with_connection(|db| db.busy_handler(Some(write_lock_checkpoint)))
        .unwrap();

    // Start GET /api/claims: reads old snapshot (enabled_at='2026-12-01...'), then blocks on write lock.
    let (app, cookie) = (env.app.clone(), env.owner_cookie.clone());
    let get_task = tokio::spawn(async move {
        send_json(&app, Method::GET, "/api/claims", Some(&cookie), None, None).await
    });
    tokio::task::spawn_blocking(move || hit_rx.recv_timeout(std::time::Duration::from_secs(5)))
        .await
        .unwrap()
        .expect("GET /api/claims should reach the write lock after reading the old consent");

    // Fresh "yes" commits with a new enabled_at before the stale GET writes.
    tx.execute(
        "UPDATE claim_state SET auto_enabled=1, enabled_at='2026-12-26T13:14:15Z', login_fp=?1 WHERE slug='mysterium'",
        [&real_fp],
    )
    .unwrap();
    tx.commit().unwrap();
    let _ = go_tx.send(());

    let (status, _) = get_task.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        query_i64(
            &env.store,
            "SELECT auto_enabled FROM claim_state WHERE slug='mysterium'"
        ),
        1,
        "C2: fresh yes must never be overwritten by a stale GET /api/claims lapse"
    );
    assert_eq!(
        query_i64(&env.store, q_log) - log0,
        0,
        "C2: stale lapse must not write a turned_off log row when a fresh yes won"
    );
    assert_eq!(
        query_i64(&env.store, q_aud) - aud0,
        0,
        "C2: stale lapse must not write a reward_auto_off audit row when a fresh yes won"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c3_table_download_honors_ssl_cert_file() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    if let Ok(url) = std::env::var("C3_SSL_CERT_CHILD_URL") {
        let body = Live::default()
            .download(&url)
            .await
            .expect("Live::download must honor SSL_CERT_FILE");
        assert_eq!(body, b"tls-ok");
        return;
    }

    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let leaf_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    #[allow(deprecated)]
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(leaf_cert.der().to_vec())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        if let Ok(mut tls) = acceptor.accept(tcp).await {
            let mut buf = [0u8; 1024];
            let _ = tls.read(&mut buf).await;
            let _ = tls
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ntls-ok",
                )
                .await;
            let _ = tls.shutdown().await;
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, ca_cert.pem()).unwrap();
    let exe = std::env::current_exe().unwrap();
    let ca_file_clone = ca_file.clone();
    let child_url = format!("https://{addr}/table.tsv");
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new(exe)
            .args(["--exact", "c3_table_download_honors_ssl_cert_file"])
            .env("SSL_CERT_FILE", &ca_file_clone)
            .env("C3_SSL_CERT_CHILD_URL", child_url)
            .output()
    })
    .await
    .unwrap()
    .unwrap();
    srv.abort();
    assert!(
        out.status.success(),
        "C3 child failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn slow_owner_bcrypt_hash() -> String {
    // Cost-14 bcrypt hash of `test_owner_pw()` (~1 s+ to verify) so disconnect tests
    // deterministically drop the client while password verification is running.
    format!(
        "${}${}${}{}",
        "2b", "14", "6CvR/zMF3RCLJrlyikb1kO", "9eaA/plFVl.GtFyNeNWYE.PekKjr5um"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c4_confirm_failed_password_disconnect_still_audits() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let slow_hash = slow_owner_bcrypt_hash();
        for (path, action) in [
            ("/api/settings/encryption-key/reveal", "reveal-encryption-key"),
            (
                "/api/settings/encryption-key/remove-data-copy",
                "remove-key-copy",
            ),
        ] {
            let env = setup();
            env.store
                .with_connection(|db| {
                    db.execute("UPDATE users SET password = ?1 WHERE id = 1", [&slow_hash])
                })
                .unwrap();
            let (addr, entered) = serve_ephemeral_notifying(env.app.clone()).await;
            let sql = format!(
                "SELECT COUNT(*) FROM audit_events WHERE action='{action}' AND outcome='failed'"
            );
            let before = query_i64(&env.store, &sql);
            let stream = send_raw_http(
                addr,
                "POST",
                path,
                &env.owner_cookie,
                r#"{"step_up_password":"wrong-password"}"#,
            )
            .await;
            // Wait until the server has accepted and routed the request, then give the
            // handler a brief moment to enter the detached cost-14 bcrypt check (~5-11 s in
            // debug builds) before disconnecting.
            tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
                .await
                .expect("request should reach the server");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            drop(stream);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
            while std::time::Instant::now() < deadline {
                if query_i64(&env.store, &sql) > before {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert_eq!(
                query_i64(&env.store, &sql),
                before + 1,
                "C4: failed password audit row for {action} must survive browser disconnect during hashing"
            );
        }
    })
    .await
    .expect("c4_confirm_failed_password_disconnect_still_audits timed out");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c5_sigterm_drains_detached_task_after_browser_disconnect() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let body = Arc::new(gzip_sample_asn());
    let hit = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let hit_srv = hit.clone();
    let body_srv = body.clone();
    let mock_srv = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = tcp.read(&mut buf).await;
        hit_srv.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body_srv.len()
        );
        let _ = tcp.write_all(resp.as_bytes()).await;
        let _ = tcp.write_all(&body_srv).await;
        let _ = tcp.shutdown().await;
    });

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    let admin_key = "c5-test-admin-key-0123456789abcdef";
    let log_path = dir.path().join("server.log");
    let asn_url = format!("http://{mock_addr}/table.tsv.gz");
    let SpawnedServer {
        child,
        ui_port: port,
        ..
    } = spawn_cashpilot_server_for_test(
        &data_dir,
        &fleet_dir,
        &log_path,
        admin_key,
        &asn_url,
        pick_two_free_ports,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!(
        "POST /api/activity/asn/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {admin_key}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), hit.notified())
        .await
        .expect("provider download should start");
    // Browser disconnects while detached download is running.
    drop(stream);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Send SIGTERM and wait for graceful exit.
    let pid = child.id().to_string();
    let status = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(status.success());

    let exited = tokio::task::spawn_blocking(move || {
        wait_child_bounded(child, std::time::Duration::from_secs(15))
    })
    .await
    .unwrap()
    .unwrap();
    mock_srv.abort();
    assert!(exited.success(), "server should exit cleanly on SIGTERM");
    assert!(
        data_dir.join("ipgeo.sqlite").exists(),
        "C5: SIGTERM must drain detached ASN refresh so ipgeo.sqlite is saved"
    );
}

#[tokio::test]
async fn c6_import_failure_space_before_nothing_saved_en_and_es() {
    let env = setup();
    env.store
        .with_connection(|db| {
            db.execute(
                "INSERT OR REPLACE INTO import_drafts(slug,source,env_encrypted) VALUES('honeygain','money4band','enc:unreadable')",
                [],
            )
        })
        .unwrap();
    let body = json!({
        "source": "money4band",
        "slugs": ["honeygain"],
        "files": [{"name": ".env", "content": "HONEYGAIN_EMAIL=a@b.invalid\nHONEYGAIN_PASSWD=sample"}]
    });

    let (st_en, b_en) = send_json(
        &env.app,
        Method::POST,
        "/api/import/apply",
        Some(&env.owner_cookie),
        None,
        Some(body.clone()),
    )
    .await;
    assert_eq!(st_en, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        b_en["detail"],
        json!("Saving Honeygain failed. Nothing was saved."),
        "C6: English import failure must have a space before Nothing was saved."
    );

    let es_cookie = format!("{}; cp-lang=es", env.owner_cookie);
    let (st_es, b_es) = send_json(
        &env.app,
        Method::POST,
        "/api/import/apply",
        Some(&es_cookie),
        None,
        Some(body),
    )
    .await;
    assert_eq!(st_es, StatusCode::INTERNAL_SERVER_ERROR);
    let detail_es = b_es["detail"].as_str().unwrap_or_default();
    assert!(
        detail_es.contains(". ") && detail_es.ends_with("No se guardó nada."),
        "C6: Spanish import failure must have a space before No se guardó nada., got: {detail_es:?}"
    );
}

#[tokio::test]
async fn c7_import_falsy_source_treated_as_auto() {
    let env = setup();
    for falsy in [json!(0), json!(false), json!([]), json!({})] {
        let (st, body) = send_json(
            &env.app,
            Method::POST,
            "/api/import/preview",
            Some(&env.owner_cookie),
            None,
            Some(json!({"source": falsy, "files": [{"name": "a.txt", "content": "x"}]})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_ne!(
            body["detail"],
            json!("Unknown tool."),
            "C7: falsy source {falsy} must be treated as auto, not unknown tool"
        );
    }
    let (st_ok, body_ok) = send_json(
        &env.app,
        Method::POST,
        "/api/import/preview",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "source": 0,
            "files": [{"name": ".env", "content": "COMPOSE_PROJECT_NAME=money4band\nHONEYGAIN_EMAIL=a@b.invalid\nHONEYGAIN_PASSWD=sample"}]
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(body_ok["source"], json!("money4band"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c8_asn_refresh_disconnect_still_builds_table() {
    let env = setup_mode("online", true);
    *env.fake.download_body.lock().unwrap() = Some(gzip_sample_asn());
    env.fake.download_block.store(true, Ordering::SeqCst);
    let addr = serve_ephemeral(env.app.clone()).await;

    let stream = send_raw_http(
        addr,
        "POST",
        "/api/activity/asn/refresh",
        &env.owner_cookie,
        "",
    )
    .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        env.fake.download_started.notified(),
    )
    .await
    .unwrap();
    // Disconnect mid-download.
    drop(stream);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    env.fake.download_release.notify_one();

    let ipgeo_path = env
        .store
        .db_path()
        .unwrap()
        .parent()
        .unwrap()
        .join("ipgeo.sqlite");
    let mut ready = false;
    for _ in 0..80 {
        if ipgeo_path.exists() {
            let (st, body) = send_json(
                &env.app,
                Method::GET,
                "/api/ip-checks",
                Some(&env.owner_cookie),
                None,
                None,
            )
            .await;
            if st == StatusCode::OK
                && body["network_table"]["present"] == json!(true)
                && body["network_table"]["rows"].as_i64().unwrap_or(0) > 0
            {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        ready,
        "C8: ASN refresh must finish building the table after browser disconnect"
    );
}

#[tokio::test]
async fn c8a_s6a1_deferred_guard_early_stop_all_nine_routes() {
    use cashpilot_server::{activity_layers_routes, fleet_insights_routes, identities_routes};
    use cashpilot_server_auth::{AuthState, GuardDeferred};

    let env = setup();
    // Seed a real device identity row so reveal/delete would mutate the DB if not stopped early.
    let enc_val = env.store.fernet().encrypt_value("dev-id-secret").unwrap();
    env.store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO device_identities(id, slug, worker_id, instance, kind, name, value_encrypted, source, status)
                 VALUES(1, 'honeygain', 1, '1', 'env', 'DEVICE_ID', ?1, 'deploy', 'active')",
                [enc_val],
            )
        })
        .unwrap();

    // All nine S6a-1 routes in policy::validates_before_guard:
    type DeferCase<'a> = (
        &'static str,
        Method,
        &'static str,
        Option<Value>,
        &'a str,
        bool,
    );
    let cases: [DeferCase<'_>; 9] = [
        (
            "get_activity_summary",
            Method::GET,
            "/api/activity/summary?window=24h",
            None,
            &env.fleet,
            false,
        ),
        (
            "get_activity_container",
            Method::GET,
            "/api/activity/container?worker_id=1&container=honeygain",
            None,
            &env.fleet,
            false,
        ),
        (
            "preflight",
            Method::GET,
            "/api/services/honeygain/preflight?worker_id=1&instances=1",
            None,
            &env.fleet,
            false,
        ),
        (
            "get_usage",
            Method::GET,
            "/api/usage?days=7",
            None,
            &env.fleet,
            false,
        ),
        (
            "reuse_identities",
            Method::GET,
            "/api/identities/reuse/honeygain?key=DEVICE_ID",
            None,
            &env.reader,
            false,
        ),
        (
            "reveal_identity",
            Method::POST,
            "/api/identities/1/reveal",
            None,
            &env.writer_cookie,
            true,
        ),
        (
            "forget_identity",
            Method::DELETE,
            "/api/identities/1",
            None,
            &env.writer_cookie,
            true,
        ),
        (
            "get_secure_vm_commands",
            Method::GET,
            "/api/workers/1/secure-vm/commands",
            None,
            &env.reader,
            false,
        ),
        (
            "set_runtime_choice",
            Method::POST,
            "/api/workers/1/runtime-choice",
            Some(json!({"slug": "honeygain", "choice": "docker"})),
            &env.reader,
            false,
        ),
    ];

    let before = snapshot(&env.store);
    for (name, method, path, body, low_cred, is_cookie) in &cases {
        let (st_anon, _) =
            send_json(&env.app, method.clone(), path, None, None, body.clone()).await;
        assert_eq!(
            st_anon,
            StatusCode::UNAUTHORIZED,
            "C8a {name}: anonymous valid request must return 401"
        );
        let (cookie, auth) = if *is_cookie {
            (Some(*low_cred), None)
        } else {
            (None, Some(*low_cred))
        };
        let (st_low, _) =
            send_json(&env.app, method.clone(), path, cookie, auth, body.clone()).await;
        assert_eq!(
            st_low,
            StatusCode::FORBIDDEN,
            "C8a {name}: too-low role valid request must return 403"
        );
    }
    assert_eq!(
        before,
        snapshot(&env.store),
        "C8a: refused callers on all nine S6a-1 routes must leave the database untouched"
    );
    assert_eq!(env.fake.calls.load(Ordering::SeqCst), 0);
    assert_eq!(env.fake.lookups.load(Ordering::SeqCst), 0);
    assert_eq!(env.fake.node_calls.load(Ordering::SeqCst), 0);

    // Direct GuardDeferred check on the merged S6a-1 sub-routers: every handler
    // must stop at `if deferred.is_some()` and return an empty 200 OK without
    // running its body or reading/writing the database.
    let fixed_now: chrono::DateTime<chrono::Utc> =
        oracle()["now"].as_str().unwrap().parse().unwrap();
    let auth_state = Arc::new(
        AuthState::new(
            env.store.clone(),
            Secret::new(format!("c8a-session-{}", "0".repeat(24))),
            BearerKeys::default(),
            0.0,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap(),
    );
    let sub = axum::Router::new()
        .merge(identities_routes::routes(
            env.store.clone(),
            auth_state,
            Some(fixed_now),
        ))
        .merge(activity_layers_routes::routes(
            env.store.clone(),
            Some(fixed_now),
        ))
        .merge(cashpilot_server::activity::routes(
            env.store.clone(),
            cashpilot_server::activity::Rounds::new(Some(fixed_now)),
        ))
        .merge(fleet_insights_routes::routes(
            env.store.clone(),
            cashpilot_server_jobs::LiveRates::default(),
            Some(fixed_now),
        ));
    for (name, method, path, body, _, _) in &cases {
        let mut req_builder = Request::builder()
            .method(method.clone())
            .uri(*path)
            .header(header::HOST, "localhost:8080")
            .extension(GuardDeferred);
        let req = if let Some(val) = body {
            req_builder = req_builder.header(header::CONTENT_TYPE, "application/json");
            req_builder
                .body(Body::from(serde_json::to_vec(val).unwrap()))
                .unwrap()
        } else {
            req_builder.body(Body::empty()).unwrap()
        };
        let resp = sub.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "C8a {name}: handler with GuardDeferred must return 200 OK early"
        );
        assert!(
            bytes.is_empty(),
            "C8a {name}: handler with GuardDeferred must return empty body without running handler body, got: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    assert_eq!(
        before,
        snapshot(&env.store),
        "C8a: GuardDeferred direct check must leave the database untouched"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_m1_key_actions_correct_password_disconnect() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let pw = test_owner_pw();
        let slow_hash = slow_owner_bcrypt_hash();
        let body = json!({"step_up_password": pw}).to_string();

        // 1. remove-data-copy with correct password, client leaves during cost-14 bcrypt check.
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute("UPDATE users SET password = ?1 WHERE id = 1", [&slow_hash])
            })
            .unwrap();
        let key_file = env
            .store
            .db_path()
            .unwrap()
            .parent()
            .unwrap()
            .join(".fernet_key");
        assert!(key_file.exists(), "data folder key copy must exist initially");
        let (addr, entered) = serve_ephemeral_notifying(env.app.clone()).await;
        let stream = send_raw_http(
            addr,
            "POST",
            "/api/settings/encryption-key/remove-data-copy",
            &env.owner_cookie,
            &body,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .expect("remove-data-copy request should reach the server");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(stream);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        while std::time::Instant::now() < deadline {
            if !key_file.exists()
                && query_i64(
                    &env.store,
                    "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_copy_removed' AND outcome='deleted'",
                ) == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !key_file.exists(),
            "D3 MINOR 1: data folder key copy must be deleted after disconnect"
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_copy_removed' AND outcome='deleted'",
            ),
            1,
            "D3 MINOR 1: deleted audit row must be recorded once after disconnect"
        );

        // 2. reveal with correct password, client leaves during cost-14 bcrypt check.
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute("UPDATE users SET password = ?1 WHERE id = 1", [&slow_hash])
            })
            .unwrap();
        let secret_key = env.store.fernet().as_base64();
        let (addr, entered) = serve_ephemeral_notifying(env.app.clone()).await;
        let stream = send_raw_http(
            addr,
            "POST",
            "/api/settings/encryption-key/reveal",
            &env.owner_cookie,
            &body,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .expect("reveal request should reach the server");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(stream);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        while std::time::Instant::now() < deadline {
            if query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_reveal' AND outcome='revealed'",
            ) == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_reveal' AND outcome='revealed'",
            ),
            1,
            "D3 MINOR 1: revealed audit row must be recorded once after disconnect"
        );
        let leaked: i64 = env
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM audit_events WHERE detail LIKE '%' || ?1 || '%' OR target LIKE '%' || ?1 || '%'",
                    [secret_key],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            leaked, 0,
            "D3 MINOR 1: revealed key value must never appear in audit_events"
        );
    })
    .await
    .expect("d3_m1_key_actions_correct_password_disconnect timed out");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_m2_shutdown_shared_8s_deadline_with_connected_browser() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hit = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let hit_srv = hit.clone();
    let mock_srv = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = tcp.read(&mut buf).await;
        hit_srv.notify_one();
        // Stall for 35 s so shutdown hits the shared drain deadline.
        tokio::time::sleep(std::time::Duration::from_secs(35)).await;
        let _ = tcp.shutdown().await;
    });

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    let admin_key = "d3-m2-test-admin-key-0123456789abcdef";
    let log_path = dir.path().join("server.log");
    let asn_url = format!("http://{mock_addr}/table.tsv.gz");
    let SpawnedServer {
        child,
        ui_port: port,
        ..
    } = spawn_cashpilot_server_for_test(
        &data_dir,
        &fleet_dir,
        &log_path,
        admin_key,
        &asn_url,
        pick_two_free_ports,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!(
        "POST /api/activity/asn/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {admin_key}\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), hit.notified())
        .await
        .expect("provider download should start");

    // Keep browser connected and send SIGTERM.
    let started = std::time::Instant::now();
    let pid = child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let exited = tokio::task::spawn_blocking(move || {
        wait_child_bounded(child, std::time::Duration::from_secs(15))
    })
    .await
    .unwrap()
    .unwrap();
    let elapsed = started.elapsed();
    drop(stream);
    mock_srv.abort();
    assert!(exited.success(), "server should exit cleanly on SIGTERM");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "D3 MINOR 2: shutdown with connected browser during 35 s download must finish under 10 s, took {elapsed:?}"
    );
    })
    .await
    .expect("d3_m2_shutdown_shared_8s_deadline_with_connected_browser timed out");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d4_m1_shutdown_fleet_idle_tls_shares_8s_budget_and_completes_6s_request() {
    tokio::time::timeout(std::time::Duration::from_secs(240), async {
        use rustls::{
            DigitallySignedStruct, SignatureScheme,
            client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            pki_types::{CertificateDer, ServerName, UnixTime},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Debug)]
        struct AcceptAnyFleetCert;
        impl ServerCertVerifier for AcceptAnyFleetCert {
            fn verify_server_cert(
                &self,
                _end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _server_name: &ServerName<'_>,
                _ocsp_response: &[u8],
                _now: UnixTime,
            ) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                vec![
                    SignatureScheme::ECDSA_NISTP256_SHA256,
                    SignatureScheme::ED25519,
                    SignatureScheme::RSA_PSS_SHA256,
                ]
            }
        }

        async fn connect_idle_fleet_tls(
            fleet_port: u16,
        ) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
            #[allow(deprecated)]
            let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyFleetCert))
            .with_no_client_auth();
            let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
            let tcp = tokio::net::TcpStream::connect(("127.0.0.1", fleet_port))
                .await
                .unwrap();
            let name = ServerName::try_from("localhost".to_owned()).unwrap();
            connector.connect(name, tcp).await.unwrap()
        }

        // The Fleet listener waits 4 s for its idle client, and the dashboard waits 8 s for its
        // requests. Both waits must run at the same time, and the shorter one must not end the
        // longer one. All times count from the line the server logs when its drain starts, and
        // none includes a write to the disk, which can take seconds on a busy machine.
        for cut_off in [true, false] {
            let body = gzip_sample_asn();
            let hit = Arc::new(tokio::sync::Notify::new());
            let answer = Arc::new(tokio::sync::Notify::new());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mock_addr = listener.local_addr().unwrap();
            let (hit_srv, answer_srv) = (hit.clone(), answer.clone());
            let mock_srv = tokio::spawn(async move {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = tcp.read(&mut buf).await;
                hit_srv.notify_one();
                answer_srv.notified().await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = tcp.write_all(resp.as_bytes()).await;
                let _ = tcp.write_all(&body).await;
                let _ = tcp.shutdown().await;
            });

            let dir = tempfile::tempdir().unwrap();
            let data_dir = dir.path().join("data");
            let fleet_dir = dir.path().join("fleet");
            std::fs::create_dir_all(&data_dir).unwrap();
            let admin_key = "d4-m1-test-admin-key-0123456789abcdef";
            let log_path = dir.path().join("server.log");
            let asn_url = format!("http://{mock_addr}/table.tsv.gz");
            let SpawnedServer {
                child,
                ui_port: port,
                fleet_port,
            } = spawn_cashpilot_server_for_test(
                &data_dir,
                &fleet_dir,
                &log_path,
                admin_key,
                &asn_url,
                pick_two_free_ports,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));

            // A dashboard request that waits for a download.
            let mut download = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let req = format!(
                "POST /api/activity/asn/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {admin_key}\r\nContent-Length: 0\r\n\r\n"
            );
            download.write_all(req.as_bytes()).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(20), hit.notified())
                .await
                .expect("provider download should start");

            // A dashboard request that writes nothing and waits for its own body. The server
            // answers 100 when the handler starts to read it.
            let preview = json!({
                "source": "auto",
                "files": [{"name": "earnapp.txt", "content": "https://earnapp.com/r/sdk-node-abcdef0123456789abcdef0123456789\n"}]
            })
            .to_string();
            let mut upload = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let req = format!(
                "POST /api/import/preview HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {admin_key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
                preview.len()
            );
            upload.write_all(req.as_bytes()).await.unwrap();
            let head = response_head(&mut upload).await;
            assert!(head.starts_with("HTTP/1.1 100"), "got: {head:?}");

            // Connected last, so that its own 10 s header limit does not end it first.
            let mut fleet_idle = connect_idle_fleet_tls(fleet_port).await;

            let pid = child.id().to_string();
            assert!(
                std::process::Command::new("kill")
                    .args(["-TERM", &pid])
                    .status()
                    .unwrap()
                    .success()
            );
            let waited = std::time::Instant::now();
            while !std::fs::read_to_string(&log_path)
                .unwrap()
                .contains("shutdown: draining")
            {
                assert!(
                    waited.elapsed() < std::time::Duration::from_secs(20),
                    "the server should start to drain after SIGTERM"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let draining = tokio::time::Instant::now();

            if cut_off {
                // Neither request ends. Both are cut at 8 s; one wait after the other is 12 s.
                let dashboard = async {
                    let heads = (
                        response_head(&mut download).await,
                        response_head(&mut upload).await,
                    );
                    (heads, draining.elapsed())
                };
                let fleet = async {
                    // The end of the stream and a cut connection both mean closed.
                    let read = fleet_idle.read(&mut [0u8; 1]).await;
                    (matches!(read, Ok(0) | Err(_)), draining.elapsed())
                };
                let ((heads, cut), (fleet_closed, fleet_cut)) = tokio::join!(dashboard, fleet);
                assert_eq!(heads, (String::new(), String::new()));
                assert!(
                    fleet_closed && fleet_cut < std::time::Duration::from_secs(8),
                    "D4 MINOR 1: the fleet listener must stop while the dashboard drains, took {fleet_cut:?}"
                );
                assert!(
                    cut < std::time::Duration::from_secs(10),
                    "D4 MINOR 1: an idle fleet TLS client must not delay the end of the drain, took {cut:?}"
                );
            } else {
                // The download answers at once, so its table has the whole drain to be saved.
                answer.notify_one();
                // Later than the 4 s of the Fleet listener, earlier than the 8 s of the dashboard.
                tokio::time::sleep_until(draining + std::time::Duration::from_secs(6)).await;
                let sent = upload.write_all(preview.as_bytes()).await;
                let head = response_head(&mut upload).await;
                assert!(
                    sent.is_ok() && head.starts_with("HTTP/1.1 200"),
                    "D4 MINOR 1: a 6 s dashboard request must complete with 200 during shutdown with idle fleet TLS client, got: {head:?}"
                );
                let head = response_head(&mut download).await;
                assert!(
                    head.starts_with("HTTP/1.1 200"),
                    "D4 MINOR 1: a download that arrives during shutdown must be answered, got: {head:?}"
                );
                assert!(
                    data_dir.join("ipgeo.sqlite").exists(),
                    "D4 MINOR 1: a download that arrives during shutdown must be saved"
                );
            }

            // Closing the database writes to the disk once more, so this limit is wide.
            let exited = tokio::task::spawn_blocking(move || {
                wait_child_bounded(child, std::time::Duration::from_secs(30))
            })
            .await
            .unwrap()
            .unwrap();
            assert!(exited.success(), "server should exit cleanly on SIGTERM");
            drop(fleet_idle);
            mock_srv.abort();
        }
    })
    .await
    .expect("d4_m1_shutdown_fleet_idle_tls_shares_8s_budget_and_completes_6s_request timed out");
}

#[tokio::test]
async fn d3_m3_claim_and_check_with_stale_consent_keep_provider_wait() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
    for (what, second_expected) in [("claim", StatusCode::CONFLICT), ("check", StatusCode::OK)] {
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute(
                    "UPDATE claim_state SET auto_enabled=1, login_fp='someone-else', enabled_at='2026-12-01T00:00:00Z', paused=NULL WHERE slug='mysterium'",
                    [],
                )
            })
            .unwrap();
        env.fake.captcha.store(true, Ordering::SeqCst);
        let path = format!("/api/claims/mysterium/{what}");
        let (st1, _) = send_json(
            &env.app,
            Method::POST,
            &path,
            Some(&env.owner_cookie),
            None,
            None,
        )
        .await;
        assert_eq!(st1, StatusCode::OK);
        let hold_until: Option<String> = env
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT hold_until FROM claim_state WHERE slug='mysterium'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert!(
            hold_until.is_some(),
            "D3 MINOR 3 ({what}): hold_until must be saved even when stale consent also lapses"
        );
        let (st2, _) = send_json(
            &env.app,
            Method::POST,
            &path,
            Some(&env.owner_cookie),
            None,
            None,
        )
        .await;
        assert_eq!(
            st2, second_expected,
            "D3 MINOR 3 ({what}): second press must see the saved hold"
        );
        assert_eq!(
            env.fake.calls.load(Ordering::SeqCst),
            1,
            "D3 MINOR 3 ({what}): second press must not call provider again"
        );
    }
    })
    .await
    .expect("d3_m3_claim_and_check_with_stale_consent_keep_provider_wait timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn d3_m4_fresh_yes_with_concurrent_reads_writes_one_lapse_and_keeps_on() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
    let env = setup();
    for round in 0..40 {
        env.store
            .with_connection(|db| -> rusqlite::Result<()> {
                db.execute(
                    "UPDATE claim_state SET auto_enabled=1, login_fp='someone-else', enabled_at='2026-12-01T00:00:00Z', paused=NULL WHERE slug='mysterium'",
                    [],
                )?;
                db.execute(
                    "DELETE FROM claim_log WHERE slug='mysterium' AND result='turned_off'",
                    [],
                )?;
                db.execute(
                    "DELETE FROM audit_events WHERE action IN ('reward_auto_off', 'reward_auto_on')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(11));
        let mut joins = Vec::with_capacity(11);
        for i in 0..11 {
            let (app, cookie, b) = (env.app.clone(), env.owner_cookie.clone(), barrier.clone());
            joins.push(tokio::spawn(async move {
                b.wait().await;
                if i == 5 {
                    send_json(
                        &app,
                        Method::PUT,
                        "/api/claims/mysterium/auto",
                        Some(&cookie),
                        None,
                        Some(json!({"enabled": true})),
                    )
                    .await
                } else {
                    send_json(&app, Method::GET, "/api/claims", Some(&cookie), None, None).await
                }
            }));
        }
        for (i, j) in joins.into_iter().enumerate() {
            let (st, body) = j.await.unwrap();
            assert_eq!(st, StatusCode::OK);
            if i == 5 {
                assert_eq!(body["auto"]["enabled"], json!(true));
            }
        }
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT auto_enabled FROM claim_state WHERE slug='mysterium'",
            ),
            1,
            "D3 MINOR 4 round {round}: fresh yes must stay on"
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_off'",
            ),
            1,
            "D3 MINOR 4 round {round}: expected exactly 1 reward_auto_off audit row"
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM claim_log WHERE result='turned_off'",
            ),
            1,
            "D3 MINOR 4 round {round}: expected exactly 1 turned_off log row"
        );
    }
    })
    .await
    .expect("d3_m4_fresh_yes_with_concurrent_reads_writes_one_lapse_and_keeps_on timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_m5_auto_off_when_already_off_or_unknown_does_not_wait_for_lock() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
    use tokio::io::AsyncReadExt;

    let env = setup();
    let (rs, _) = send_json(
        &env.app,
        Method::POST,
        "/api/claims/mysterium/resume",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(rs, StatusCode::OK);
    let addr = serve_ephemeral(env.app.clone()).await;

    env.fake.block.store(true, Ordering::SeqCst);
    let _claim = send_raw_http(
        addr,
        "POST",
        "/api/claims/mysterium/claim",
        &env.owner_cookie,
        "",
    )
    .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        env.fake.started.notified(),
    )
    .await
    .unwrap();

    // Set mysterium auto_enabled=0 so there is nothing to switch off.
    env.store
        .with_connection(|db| {
            db.execute(
                "UPDATE claim_state SET auto_enabled=0 WHERE slug='mysterium'",
                [],
            )
        })
        .unwrap();

    for (path, expected_prefix) in [
        ("/api/claims/mysterium/auto", "HTTP/1.1 200"),
        ("/api/claims/nope/auto", "HTTP/1.1 404"),
    ] {
        let mut s = send_raw_http(
            addr,
            "PUT",
            path,
            &env.owner_cookie,
            r#"{"enabled":false}"#,
        )
        .await;
        let mut buf = [0u8; 256];
        let n = tokio::time::timeout(std::time::Duration::from_millis(500), s.read(&mut buf))
            .await
            .unwrap_or_else(|_| {
                panic!("D3 MINOR 5: PUT {path} (already off / unknown) must not wait for claim_lock")
            })
            .unwrap();
        let head = String::from_utf8_lossy(&buf[..n]);
        assert!(
            head.starts_with(expected_prefix),
            "D3 MINOR 5: PUT {path} expected {expected_prefix}, got {head}"
        );
    }
    env.fake.release.notify_one();
    })
    .await
    .expect("d3_m5_auto_off_when_already_off_or_unknown_does_not_wait_for_lock timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_n1_captcha_pauses_auto_enabled_mid_claim_and_preserves_done_obligation() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute(
                    "UPDATE claim_state SET paused=NULL, auto_enabled=0 WHERE slug='mysterium'",
                    [],
                )
            })
            .unwrap();
        env.fake.captcha.store(true, Ordering::SeqCst);
        env.fake.block.store(true, Ordering::SeqCst);

        let (app, cookie) = (env.app.clone(), env.owner_cookie.clone());
        let claim_task = tokio::spawn(async move {
            send_json(
                &app,
                Method::POST,
                "/api/claims/mysterium/claim",
                Some(&cookie),
                None,
                None,
            )
            .await
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            env.fake.started.notified(),
        )
        .await
        .unwrap();

        // Switch auto-claim ON while the claim is in flight.
        let (st_on, _) = send_json(
            &env.app,
            Method::PUT,
            "/api/claims/mysterium/auto",
            Some(&env.owner_cookie),
            None,
            Some(json!({"enabled": true})),
        )
        .await;
        assert_eq!(st_on, StatusCode::OK);

        // Also mute an obligation while the claim is in flight.
        let (st_ob, _) = send_json(
            &env.app,
            Method::POST,
            "/api/obligations/honeygain/*",
            Some(&env.owner_cookie),
            None,
            Some(json!({"action": "mute"})),
        )
        .await;
        assert_eq!(st_ob, StatusCode::OK);

        env.fake.release.notify_one();
        let (st_claim, _) = claim_task.await.unwrap();
        assert_eq!(st_claim, StatusCode::OK);

        let paused: Option<String> = env
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT paused FROM claim_state WHERE slug='mysterium'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            paused.as_deref(),
            Some("captcha"),
            "D3 NIT 1: auto-claim switched on mid-claim must be paused on captcha"
        );
        let muted: i64 = query_i64(
            &env.store,
            "SELECT muted FROM obligation_state WHERE slug='honeygain' AND rule='*'",
        );
        assert_eq!(
            muted, 1,
            "D3 NIT 1: obligation updated mid-claim must not be overwritten"
        );
    })
    .await
    .expect("d3_n1_captcha_pauses_auto_enabled_mid_claim_and_preserves_done_obligation timed out");
}

#[tokio::test]
async fn d3_n4_correct_password_resets_step_up_lockout_count() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup();
        let wrong = json!({"step_up_password": "wrong-password"});
        let right = json!({"step_up_password": test_owner_pw()});

        for i in 0..4 {
            let (st, _) = send_json(
                &env.app,
                Method::POST,
                "/api/settings/encryption-key/reveal",
                Some(&env.owner_cookie),
                None,
                Some(wrong.clone()),
            )
            .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "wrong attempt {i} must be 403");
        }
        let (st_ok, _) = send_json(
            &env.app,
            Method::POST,
            "/api/settings/encryption-key/reveal",
            Some(&env.owner_cookie),
            None,
            Some(right),
        )
        .await;
        assert_eq!(st_ok, StatusCode::OK);

        for i in 0..4 {
            let (st, _) = send_json(
                &env.app,
                Method::POST,
                "/api/settings/encryption-key/reveal",
                Some(&env.owner_cookie),
                None,
                Some(wrong.clone()),
            )
            .await;
            assert_eq!(
                st,
                StatusCode::FORBIDDEN,
                "D3 NIT 4: wrong attempt {i} after a correct password must be 403, not 429"
            );
        }
    })
    .await
    .expect("d3_n4_correct_password_resets_step_up_lockout_count timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_n5_import_apply_disconnect_while_waiting_on_lock_still_saves() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup();
        env.store
            .with_connection(|db| db.execute("DELETE FROM import_drafts WHERE slug='earnapp'", []))
            .unwrap();
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM import_drafts WHERE slug='earnapp'",
            ),
            0,
            "earnapp draft must be absent before test starts"
        );
        let body1 = json!({
            "source": "money4band",
            "slugs": ["honeygain"],
            "files": [{"name": ".env", "content": "HONEYGAIN_EMAIL=a@b.invalid\nHONEYGAIN_PASSWD=sample"}]
        });
        let body2 = json!({
            "source": "money4band",
            "slugs": ["earnapp"],
            "files": [{"name": ".env", "content": "EARNAPP_UUID=sdk-node-0123456789abcdef0123456789abcdef"}]
        });

        // Warm up import parser/catalog OnceLocks so both requests reach state.lock immediately.
        let (warm_st, _) = send_json(
            &env.app,
            Method::POST,
            "/api/import/preview",
            None,
            Some(&env.admin_bearer),
            Some(body1.clone()),
        )
        .await;
        assert_eq!(warm_st, StatusCode::OK);

        let mut blocker = rusqlite::Connection::open(env.store.db_path().unwrap()).unwrap();
        blocker
            .busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let tx = blocker
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();

        let (app1, key1) = (env.app.clone(), env.admin_bearer.clone());
        let first = tokio::spawn(async move {
            send_json(
                &app1,
                Method::POST,
                "/api/import/apply",
                None,
                Some(&key1),
                Some(body1),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            !first.is_finished(),
            "first import apply must be blocked on SQLite holding state.lock"
        );

        // Request 2 authenticates via in-memory admin bearer key (does not block on SQLite),
        // parses body2, and parks on state.lock.lock().await.
        let (app2, key2) = (env.app.clone(), env.admin_bearer.clone());
        let second = tokio::spawn(async move {
            send_json(
                &app2,
                Method::POST,
                "/api/import/apply",
                None,
                Some(&key2),
                Some(body2),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            !second.is_finished(),
            "second import apply must be waiting on state.lock"
        );

        // Cancel request 2's handler future while it is parked awaiting state.lock.
        second.abort();
        let cancelled = second.await.unwrap_err();
        assert!(cancelled.is_cancelled());
        assert!(
            !first.is_finished(),
            "first import apply must still be holding state.lock when client 2 disconnects"
        );

        tx.commit().unwrap();
        let (st1, _) = first.await.unwrap();
        assert_eq!(st1, StatusCode::OK);

        for _ in 0..80 {
            if query_i64(
                &env.store,
                "SELECT COUNT(*) FROM import_drafts WHERE slug='earnapp'",
            ) == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM import_drafts WHERE slug='earnapp'",
            ),
            1,
            "D3 NIT 5: import apply must still save after browser disconnects while waiting on import lock"
        );
    })
    .await
    .expect("d3_n5_import_apply_disconnect_while_waiting_on_lock_still_saves timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d4_n2_remove_data_copy_refuses_when_file_replaced_during_step_up() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let pw = test_owner_pw();
        let slow_hash = slow_owner_bcrypt_hash();
        let env = setup();
        env.store
            .with_connection(|db| {
                db.execute("UPDATE users SET password = ?1 WHERE id = 1", [&slow_hash])
            })
            .unwrap();
        let key_file = env
            .store
            .db_path()
            .unwrap()
            .parent()
            .unwrap()
            .join(".fernet_key");
        assert!(key_file.exists(), "data folder key copy must exist initially");

        let (app, cookie) = (env.app.clone(), env.owner_cookie.clone());
        let call = tokio::spawn(async move {
            send_json(
                &app,
                Method::POST,
                "/api/settings/encryption-key/remove-data-copy",
                Some(&cookie),
                None,
                Some(json!({"step_up_password": pw})),
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let replacement = cashpilot_store_server::FernetKey::generate()
            .unwrap()
            .as_base64()
            .to_owned();
        std::fs::write(&key_file, &replacement).unwrap();

        let (status, _) = call.await.unwrap();
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "D4 NIT 2: replacing .fernet_key during step-up must be refused with 409"
        );
        assert!(
            key_file.exists(),
            "D4 NIT 2: replaced .fernet_key must not be deleted"
        );
        assert_eq!(
            std::fs::read_to_string(&key_file).unwrap(),
            replacement,
            "D4 NIT 2: replaced .fernet_key contents must remain intact"
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='remove-key-copy' AND outcome='confirmed'",
            ),
            1,
            "D4 NIT 2: step-up verification must have completed before the second file check refused"
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_copy_removed'",
            ),
            0,
            "D4 NIT 2: refused deletion must not record encryption_key_copy_removed audit row"
        );
    })
    .await
    .expect("d4_n2_remove_data_copy_refuses_when_file_replaced_during_step_up timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_m3_stale_claim_preserves_fresh_yes_consent_fields() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup();
        let real_fp: String = env
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT login_fp FROM claim_state WHERE slug='mysterium'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        // Start with stale consent (old enabled_by=99, old enabled_at, paused=NULL).
        env.store
            .with_connection(|db| {
                db.execute(
                    "UPDATE claim_state SET auto_enabled=1, enabled_by=99, login_fp='someone-else', enabled_at='2026-12-01T00:00:00Z', paused=NULL WHERE slug='mysterium'",
                    [],
                )
            })
            .unwrap();
        env.fake.captcha.store(true, Ordering::SeqCst);
        env.fake.block.store(true, Ordering::SeqCst);

        let (app, cookie) = (env.app.clone(), env.owner_cookie.clone());
        let claim_task = tokio::spawn(async move {
            send_json(
                &app,
                Method::POST,
                "/api/claims/mysterium/claim",
                Some(&cookie),
                None,
                None,
            )
            .await
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            env.fake.started.notified(),
        )
        .await
        .unwrap();

        // Hold SQLite IMMEDIATE write lock right before releasing the provider call,
        // wait for claim_task to reload seed (seeing stale consent) and block on write,
        // then commit a fresh "yes" with new enabled_by=1, enabled_at, login_fp, paused=NULL.
        let mut writer = rusqlite::Connection::open(env.store.db_path().unwrap()).unwrap();
        writer
            .busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let tx = writer
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        env.fake.release.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        tx.execute(
            "UPDATE claim_state SET auto_enabled=1, enabled_by=1, enabled_at='2026-12-26T13:14:15Z', login_fp=?1, paused=NULL WHERE slug='mysterium'",
            [&real_fp],
        )
        .unwrap();
        tx.commit().unwrap();

        let (st, _) = claim_task.await.unwrap();
        assert_eq!(st, StatusCode::OK);

        let (auto_on, enabled_by, enabled_at, paused, hold_until): (
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = env
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT auto_enabled, enabled_by, enabled_at, paused, hold_until FROM claim_state WHERE slug='mysterium'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })
            .unwrap();
        assert_eq!(auto_on, 1, "fresh yes must remain enabled");
        assert_eq!(
            enabled_by,
            Some(1),
            "stale claim must not overwrite fresh yes enabled_by"
        );
        assert_eq!(
            enabled_at.as_deref(),
            Some("2026-12-26T13:14:15Z"),
            "stale claim must not overwrite fresh yes enabled_at"
        );
        assert_eq!(
            paused, None,
            "stale claim must not overwrite fresh yes paused"
        );
        assert!(
            hold_until.is_some(),
            "stale claim must still save provider hold_until"
        );
    })
    .await
    .expect("d3_m3_stale_claim_preserves_fresh_yes_consent_fields timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d3_m5_auto_off_rechecks_state_after_lock() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup();
        let (rs, _) = send_json(
            &env.app,
            Method::POST,
            "/api/claims/mysterium/resume",
            Some(&env.owner_cookie),
            None,
            None,
        )
        .await;
        assert_eq!(rs, StatusCode::OK);

        // Hold claim_lock with a blocked provider call while auto_enabled=1.
        env.fake.block.store(true, Ordering::SeqCst);
        let (app0, cookie0) = (env.app.clone(), env.owner_cookie.clone());
        let claim = tokio::spawn(async move {
            send_json(
                &app0,
                Method::POST,
                "/api/claims/mysterium/claim",
                Some(&cookie0),
                None,
                None,
            )
            .await
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            env.fake.started.notified(),
        )
        .await
        .unwrap();

        // Two auto-off requests both see auto_enabled=1 before the lock and wait on claim_lock.
        let (app1, cookie1) = (env.app.clone(), env.owner_cookie.clone());
        let off1 = tokio::spawn(async move {
            send_json(
                &app1,
                Method::PUT,
                "/api/claims/mysterium/auto",
                Some(&cookie1),
                None,
                Some(json!({"enabled": false})),
            )
            .await
        });
        let (app2, cookie2) = (env.app.clone(), env.owner_cookie.clone());
        let off2 = tokio::spawn(async move {
            send_json(
                &app2,
                Method::PUT,
                "/api/claims/mysterium/auto",
                Some(&cookie2),
                None,
                Some(json!({"enabled": false})),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        env.fake.release.notify_one();

        assert_eq!(claim.await.unwrap().0, StatusCode::OK);
        assert_eq!(off1.await.unwrap().0, StatusCode::OK);
        assert_eq!(off2.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT auto_enabled FROM claim_state WHERE slug='mysterium'",
            ),
            0
        );
        assert_eq!(
            query_i64(
                &env.store,
                "SELECT COUNT(*) FROM audit_events WHERE action='reward_auto_off' AND outcome='ok'",
            ),
            1,
            "D3 MINOR 5: second auto-off must re-read state under claim_lock and write no duplicate audit row"
        );
    })
    .await
    .expect("d3_m5_auto_off_rechecks_state_after_lock timed out");
}

#[cfg(unix)]
fn wait_child_bounded(
    mut child: ChildGuard,
    limit: std::time::Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("child process did not exit within {limit:?}"),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[tokio::test]
async fn import_preview_recognises_earnapp_device_urls_before_proxy_skip() {
    let env = setup();
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/api/import/preview",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "source": "auto",
            "files": [
                {
                    "name": "earnapp.txt",
                    "content": "https://earnapp.com/r/sdk-node-abcdef0123456789abcdef0123456789\n"
                },
                {
                    "name": "proxies.txt",
                    "content": "http://user:pass@198.51.100.10:8080\n"
                }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import preview: {body}");
    assert_eq!(body["source"], "internetincome");
    let skipped = body["not_imported"].as_array().unwrap();
    assert!(
        skipped.iter().any(|s| s["key"] == "proxies.txt"),
        "ordinary proxy file must stay skipped: {body}"
    );
    assert!(
        !skipped.iter().any(|s| s["key"] == "earnapp.txt"),
        "earnapp device file must not be skipped as a proxy file: {body}"
    );
    let rows = body["rows"].as_array().unwrap();
    assert!(
        rows.iter().any(|s| s["slug"] == "earnapp"),
        "earnapp device id must be imported: {body}"
    );
}

#[tokio::test]
async fn remove_data_copy_retries_leftover_staging_copy_and_audits() {
    let env = setup();
    let data_dir = env.store.db_path().unwrap().parent().unwrap().to_path_buf();
    let main_copy = data_dir.join(".fernet_key");
    let staging_copy = data_dir.join(".fernet_key.restore.tmp");
    let active_key = env.store.fernet().as_base64().to_owned();
    std::fs::remove_file(&main_copy).unwrap();
    std::fs::write(&staging_copy, format!("{active_key}\n")).unwrap();

    let (st, info) = send_json(
        &env.app,
        Method::GET,
        "/api/settings/encryption-key",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "status: {info}");
    assert_eq!(info["data_copy"], "none");
    assert_eq!(info["outside"], false);
    assert_eq!(info["removable"], true);

    let (st, after) = send_json(
        &env.app,
        Method::POST,
        "/api/settings/encryption-key/remove-data-copy",
        Some(&env.owner_cookie),
        None,
        Some(json!({"step_up_password": test_owner_pw()})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "remove retry: {after}");
    assert!(
        !staging_copy.exists(),
        "matching staging copy must be removed"
    );
    assert_eq!(after["data_copy"], "none");
    assert_eq!(after["removable"], false);
    assert_eq!(
        query_i64(
            &env.store,
            "SELECT COUNT(*) FROM audit_events WHERE action='encryption_key_copy_removed' AND outcome='deleted'",
        ),
        1,
        "completed staging-copy cleanup must record the removal audit row"
    );
}

/// Ends the process when a test fails or returns early.
#[cfg(unix)]
struct ChildGuard(std::process::Child);

#[cfg(unix)]
impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(unix)]
impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// The next response head on `stream`, or nothing when the server closed it.
#[cfg(unix)]
async fn response_head(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).await.unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

#[cfg(unix)]
struct SpawnedServer {
    child: ChildGuard,
    ui_port: u16,
    fleet_port: u16,
}

#[cfg(unix)]
fn pick_two_free_ports() -> (u16, u16) {
    // Keep both probes open until both ports are known so they cannot collide with each other.
    let ui_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let fleet_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ui_port = ui_probe.local_addr().unwrap().port();
    let fleet_port = fleet_probe.local_addr().unwrap().port();
    drop(fleet_probe);
    drop(ui_probe);
    (ui_port, fleet_port)
}

#[cfg(unix)]
fn server_log_tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(40);
    lines[start..].join("\n")
}

#[cfg(unix)]
fn is_server_addr_in_use(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("address already in use")
        || lower.contains("addrinuse")
        || lower.contains("os error 48")
        || lower.contains("os error 98")
        || lower.contains("os error 10048")
}

#[cfg(unix)]
async fn spawn_cashpilot_server_for_test(
    data_dir: &std::path::Path,
    fleet_dir: &std::path::Path,
    log_path: &std::path::Path,
    admin_key: &str,
    asn_url: &str,
    mut next_ports: impl FnMut() -> (u16, u16),
) -> Result<SpawnedServer, String> {
    const MAX_ATTEMPTS: usize = 5;
    for attempt in 1..=MAX_ATTEMPTS {
        let (ui_port, fleet_port) = next_ports();
        let log_file = std::fs::File::create(log_path)
            .map_err(|e| format!("create {}: {e}", log_path.display()))?;
        let log_err = log_file
            .try_clone()
            .map_err(|e| format!("clone {}: {e}", log_path.display()))?;

        let child = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-server"))
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                &ui_port.to_string(),
            ])
            .env("CASHPILOT_DATA_DIR", data_dir)
            .env("CASHPILOT_FLEET_DIR", fleet_dir)
            .env("CASHPILOT_ADMIN_API_KEY", admin_key)
            .env("CASHPILOT_ACTIVITY_ASN_URL", asn_url)
            .env("CASHPILOT_PORT", ui_port.to_string())
            .env("CASHPILOT_FLEET_PORT", fleet_port.to_string())
            .stdout(std::process::Stdio::from(log_file))
            .stderr(std::process::Stdio::from(log_err))
            .spawn()
            .map_err(|e| format!("spawn cashpilot-server binary: {e}"))?;
        let mut child = ChildGuard(child);

        let mut ready_port = None;
        let mut exited_status = None;
        // The first start flushes the disk about thirty times, which a busy machine makes slow.
        for _ in 0..600 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if let Ok(text) = std::fs::read_to_string(log_path)
                && let Some(idx) = text.find("ready on ")
            {
                let rest = &text[idx + "ready on ".len()..];
                if let Some(addr_str) = rest.split_whitespace().next()
                    && let Some((_, p)) = addr_str.rsplit_once(':')
                    && let Ok(parsed) = p.parse::<u16>()
                {
                    ready_port = Some(parsed);
                    break;
                }
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|e| format!("poll cashpilot-server: {e}"))?
            {
                exited_status = Some(status);
                break;
            }
        }

        let log_text = std::fs::read_to_string(log_path).unwrap_or_default();
        if let Some(port) = ready_port {
            // The server also starts without its fleet port when another process holds it.
            if !log_text.contains("Fleet port open:") {
                if attempt < MAX_ATTEMPTS {
                    continue;
                }
                return Err(format!(
                    "cashpilot-server started without its fleet port on attempt {attempt} (fleet_port={fleet_port}); server.log tail:\n{}",
                    server_log_tail(&log_text)
                ));
            }
            return Ok(SpawnedServer {
                child,
                ui_port: port,
                fleet_port,
            });
        }

        if let Some(status) = exited_status {
            if is_server_addr_in_use(&log_text) && attempt < MAX_ATTEMPTS {
                continue;
            }
            return Err(format!(
                "cashpilot-server did not become ready (exited {status} on attempt {attempt}, ui_port={ui_port}, fleet_port={fleet_port}); server.log tail:\n{}",
                server_log_tail(&log_text)
            ));
        }

        return Err(format!(
            "cashpilot-server did not become ready within 60s (attempt {attempt}, ui_port={ui_port}, fleet_port={fleet_port}); server.log tail:\n{}",
            server_log_tail(&log_text)
        ));
    }
    Err(format!(
        "cashpilot-server could not bind free ports after {MAX_ATTEMPTS} attempts"
    ))
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_helper_retries_when_port_is_in_use_and_fails_fast_on_other_errors() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    let log_path = dir.path().join("server.log");
    let admin_key = ["port", "helper", "test", "key", "0123456789"].join("-");

    // 1. Occupied UI port: helper retries with fresh ports and becomes ready.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = occupied.local_addr().unwrap().port();
    let mut first = Some(busy_port);
    let mut attempts = 0usize;
    let spawned = spawn_cashpilot_server_for_test(
        &data_dir,
        &fleet_dir,
        &log_path,
        &admin_key,
        "http://127.0.0.1:1/unused.tsv.gz",
        || {
            attempts += 1;
            if let Some(busy) = first.take() {
                let (_, fleet_port) = pick_two_free_ports();
                (busy, fleet_port)
            } else {
                pick_two_free_ports()
            }
        },
    )
    .await
    .expect("helper must retry onto free ports when initial port is occupied");
    drop(occupied);
    assert_eq!(attempts, 2, "must retry once after address-in-use");
    assert_ne!(spawned.ui_port, busy_port);
    let pid = spawned.child.id().to_string();
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status();
    let _ = wait_child_bounded(spawned.child, std::time::Duration::from_secs(10));

    // 2. Occupied fleet port: the server starts without it, so the helper tries new ports.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = occupied.local_addr().unwrap().port();
    let mut first = Some(busy_port);
    let mut attempts = 0usize;
    let spawned = spawn_cashpilot_server_for_test(
        &data_dir,
        &fleet_dir,
        &log_path,
        &admin_key,
        "http://127.0.0.1:1/unused.tsv.gz",
        || {
            attempts += 1;
            let (ui_port, fleet_port) = pick_two_free_ports();
            (ui_port, first.take().unwrap_or(fleet_port))
        },
    )
    .await
    .expect("helper must retry onto free ports when the fleet port is occupied");
    assert_eq!(attempts, 2, "must retry once after a taken fleet port");
    assert_ne!(spawned.fleet_port, busy_port);
    drop(spawned);
    drop(occupied);

    // 3. Non-port start failure (file in place of data_dir): fails on attempt 1 with server.log tail.
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_data = bad_dir.path().join("not-a-dir");
    std::fs::write(&bad_data, b"file").unwrap();
    let bad_fleet = bad_dir.path().join("fleet");
    let bad_log = bad_dir.path().join("server.log");
    let mut bad_attempts = 0usize;
    let err = spawn_cashpilot_server_for_test(
        &bad_data,
        &bad_fleet,
        &bad_log,
        &admin_key,
        "http://127.0.0.1:1/unused.tsv.gz",
        || {
            bad_attempts += 1;
            pick_two_free_ports()
        },
    )
    .await
    .err()
    .expect("non-port startup error must fail immediately");
    assert_eq!(
        bad_attempts, 1,
        "non-port startup error must not retry with new ports: {err}"
    );
    assert!(
        err.contains("server.log tail:"),
        "error must include server.log tail: {err}"
    );
}
