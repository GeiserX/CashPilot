//! `GET /api/credentials/health`: how old a saved login is, when it dies, and what the
//! report says about it. A token that states its own expiry is judged by that.
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const KEY: &str = "credential-health-read-key-0123";
const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap()
}

struct Env {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
}

/// Save each (key, value, minutes since it was saved) and start the server at `now()`.
fn env(saved: &[(&str, &str, i64)]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    for (key, value, age) in saved {
        store.set_config(key, value).unwrap();
        let at = now() - Duration::minutes(*age);
        store.with_connection(|c| {
            c.execute(
                "UPDATE config SET updated_at = ?2 WHERE key = ?1",
                [*key, &at.format("%Y-%m-%d %H:%M:%S").to_string()],
            )
            .unwrap();
        });
    }
    let app = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("credential-health-session-0123456789"),
        bearer: BearerKeys {
            admin: Some(Secret::new(KEY)),
            readonly: None,
            fleet: None,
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
        fixed_now: Some(now()),
    })
    .unwrap()
    .ui;
    Env {
        _dir: dir,
        store,
        app,
    }
}

impl Env {
    /// The provider refused the saved login on the last run, or only did not answer.
    fn alert(&self, slug: &str, category: &str) {
        self.store.with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, category, created_at) \
                 VALUES ('collector', ?1, 'failed', ?2, '2026-12-24 11:00:00')",
                [slug, category],
            )
            .unwrap();
        });
    }

    async fn report(&self) -> Value {
        let request = Request::get("/api/credentials/health")
            .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Body::empty())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap()
    }

    async fn field(&self, name: &str) -> Value {
        let report = self.report().await;
        report
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["field"] == name)
            .unwrap_or_else(|| panic!("no {name} in {report}"))
            .clone()
    }
}

fn token(claims: &Value) -> String {
    format!(
        "{}.{}.signature-not-checked",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

/// A token issued `age` minutes ago that dies in `left` minutes.
fn lasting(age: i64, left: i64) -> String {
    token(&json!({
        "iat": (now() - Duration::minutes(age)).timestamp(),
        "exp": (now() + Duration::minutes(left)).timestamp(),
    }))
}

#[tokio::test]
async fn a_token_is_judged_by_its_own_expiry() {
    for (age, left, status, hours) in [
        (67 * DAY, -60 * DAY, "likely_expired", 7 * 24),
        (6 * DAY, 20 * HOUR, "expiring_soon", 164),
        // The last quarter of a long one, and two days of a short one.
        (285 * DAY, 80 * DAY, "expiring_soon", 365 * 24),
        (285 * DAY, 120 * DAY, "fresh", 405 * 24),
        (DAY, 47 * HOUR, "expiring_soon", 71),
        (DAY, 49 * HOUR, "fresh", 73),
        (65 * DAY, 300 * DAY, "fresh", 365 * 24),
        (DAY, 3650 * DAY, "fresh", 3651 * 24),
    ] {
        let value = lasting(age, left);
        let env = env(&[("grass_access_token", &value, age)]);
        let row = env.field("access_token").await;
        assert_eq!(row["status"], status, "{age} {left}: {row}");
        assert_eq!(row["expected_lifetime_hours"], hours, "{age} {left}");
        let dies = now() + Duration::minutes(left);
        assert_eq!(
            row["expires_at"],
            dies.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
        );
        // The report holds dates and verdicts, and no part of the token.
        let report = env.report().await.to_string();
        for part in value.split('.') {
            assert!(!report.contains(part), "{report}");
        }
    }
    let value = token(&json!({"exp": (now() + Duration::days(300)).timestamp()}));
    let row = env(&[("grass_access_token", &value, DAY)])
        .field("access_token")
        .await;
    assert_eq!(row["status"], "fresh", "no issue date");
    assert!(row["expected_lifetime_hours"].is_null());
}

#[tokio::test]
async fn a_value_without_a_readable_expiry_is_not_alarmed_about() {
    let odd: Vec<String> = [
        json!({"sub": "x"}),
        json!({"exp": true}),
        json!({"exp": "2027-01-01"}),
        json!({"exp": 1e20}),
        // Milliseconds: a date about 57,000 years away is not an expiry.
        json!({"exp": now().timestamp_millis()}),
        json!([1, 2, 3]),
    ]
    .iter()
    .map(token)
    .collect();
    let plain = [
        "opaque-cookie",
        "a.b",
        "a.b.c.d",
        "not.base64!.here",
        "a..c",
    ];
    for value in odd.iter().map(String::as_str).chain(plain) {
        let row = env(&[("grass_access_token", value, 400 * DAY)])
            .field("access_token")
            .await;
        assert_eq!(row["status"], "no_known_expiry", "{value}: {row}");
        assert!(row.get("expires_at").is_none(), "{value}: {row}");
        assert_eq!(row["age_hours"], 9600.0, "{value}: {row}");
    }

    // A value that no longer decrypts still has an age.
    let env = env(&[("grass_access_token", &lasting(DAY, DAY), DAY)]);
    let other = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .encrypt_value("x")
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE config SET value = ?1 WHERE key = 'grass_access_token'",
            [other],
        )
        .unwrap();
    });
    assert_eq!(env.field("access_token").await["status"], "no_known_expiry");
}

#[tokio::test]
async fn a_two_hour_cookie_warns_before_it_dies() {
    for (age, status) in [
        (12, "fresh"),
        (96, "expiring_soon"),
        (180, "likely_expired"),
    ] {
        let env = env(&[("bytelixir_session_cookie", "cookie-value", age)]);
        let row = env.field("session_cookie").await;
        assert_eq!(row["status"], status, "{age} min: {row}");
        assert_eq!(row["expected_lifetime_hours"], 2);
        assert!(row["why"].as_str().unwrap().contains("2 hours"));
        assert_eq!(
            row["durable_alternative_missing"],
            json!(["remember_web", "xsrf_token"])
        );
        assert!(!env.report().await.to_string().contains("cookie-value"));
    }
    assert_eq!(env(&[]).report().await, json!([]), "nothing saved");
}

/// The remember-me cookie makes a new session on each run, so the age of the session
/// cookie is no reason to renew it.
#[tokio::test]
async fn a_short_cookie_with_its_lasting_one_is_not_expired() {
    let age = 89 * DAY;
    let saved = [
        ("bytelixir_session_cookie", "c1", age),
        ("bytelixir_remember_web", "c2", age),
        ("bytelixir_xsrf_token", "c3", age),
    ];
    let covered = env(&saved);
    let row = covered.field("session_cookie").await;
    assert_eq!(row["status"], "no_known_expiry", "{row}");
    assert!(row["expected_lifetime_hours"].is_null());
    assert!(row.get("durable_alternative_missing").is_none());
    let why = row["why"].as_str().unwrap();
    assert!(
        why.contains("remember_web") && !why.contains("afternoon"),
        "{why}"
    );
    assert_eq!(covered.field("remember_web").await["status"], "fresh");

    // One of the two is not enough.
    let row = env(&saved[..2]).field("session_cookie").await;
    assert_eq!(row["status"], "likely_expired", "{row}");
    assert_eq!(row["durable_alternative_missing"], json!(["xsrf_token"]));

    // A refusal by the provider is the reason now, whatever the age.
    covered.alert("bytelixir", "auth");
    let row = covered.field("session_cookie").await;
    assert_eq!(row["status"], "likely_expired");
    let why = row["why"].as_str().unwrap();
    assert!(why.contains("rejected the saved credentials"), "{why}");
}

#[tokio::test]
async fn only_a_refusal_makes_a_login_without_a_lifetime_expired() {
    for (slug, field, value) in [
        ("traffmonetizer", "token", "id|secret".to_owned()),
        // A refusal also beats a token that says it is fresh.
        ("grass", "access_token", lasting(5 * DAY, 300 * DAY)),
    ] {
        let env = env(&[(&format!("{slug}_{field}"), &value, 12 * DAY)]);
        let calm = env.field(field).await;
        assert_ne!(calm["status"], "likely_expired", "{calm}");
        assert_eq!(calm["age_hours"], 288.0);
        env.alert(slug, "transient");
        assert_eq!(
            env.field(field).await["status"],
            calm["status"],
            "an outage"
        );
        env.store.with_connection(|c| {
            c.execute("DELETE FROM alerts", []).unwrap();
        });
        env.alert(slug, "auth");
        assert_eq!(env.field(field).await["status"], "likely_expired");
    }
}
