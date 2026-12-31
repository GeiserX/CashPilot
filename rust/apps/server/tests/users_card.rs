//! The Users card on Settings (`app/static/js/users.js`) against the live routes:
//! who gets it, and the answers of `POST /register` that its add form reads.
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "StrongPass123!";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    owner: String,
    writer: String,
    viewer: String,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(PASSWORD).unwrap();
    store.with_connection(|conn| {
        for role in ["owner", "writer", "viewer"] {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES (?1, ?2, ?1)",
                [role, hash.as_str()],
            )
            .unwrap();
        }
    });
    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("users-card-secret-0123456789abcdef"),
        bearer: BearerKeys::default(),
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
    let cookie = |uid, role: Role| {
        let token = routers.auth.sessions.create_token(uid, role.as_str(), role);
        format!("cashpilot_session={token}")
    };
    Env {
        owner: cookie(1, Role::Owner),
        writer: cookie(2, Role::Writer),
        viewer: cookie(3, Role::Viewer),
        _dir: dir,
        app: routers.ui,
    }
}

async fn send(
    e: &Env,
    method: &str,
    uri: &str,
    cookie: &str,
    kind: &str,
    body: &str,
) -> (u16, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, kind)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = e.app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn users(e: &Env) -> Vec<(i64, String, String)> {
    let (status, body) = send(e, "GET", "/api/users", &e.owner, JSON, "").await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Vec<Value>>(&body)
        .unwrap()
        .iter()
        .map(|u| {
            let text = |key: &str| u[key].as_str().unwrap().to_owned();
            (u["id"].as_i64().unwrap(), text("username"), text("role"))
        })
        .collect()
}

#[tokio::test]
async fn only_an_owner_gets_the_users_card() {
    let e = env();
    let (status, page) = send(&e, "GET", "/settings", &e.owner, JSON, "").await;
    assert_eq!(status, 200);
    // The card knows its reader's own row by this name.
    assert!(page.contains(r#"id="set-users" aria-labelledby="h-users" data-self="owner""#));
    assert!(page.contains("/static/js/users.js?v="));
    let (status, _) = send(&e, "GET", "/static/js/users.js", &e.owner, JSON, "").await;
    assert_eq!(status, 200);

    let form = format!("username=sneaky&password={PASSWORD}&password_confirm={PASSWORD}");
    let role = json!({"role": "viewer"}).to_string();
    let password = json!({"new_password": "ReplacementPass123!"}).to_string();
    for cookie in [&e.writer, &e.viewer] {
        let (status, page) = send(&e, "GET", "/settings", cookie, JSON, "").await;
        assert_eq!(status, 403);
        assert!(!page.contains("set-users"));
        for (method, uri, kind, body) in [
            ("GET", "/api/users", JSON, ""),
            ("PATCH", "/api/users/1", JSON, role.as_str()),
            ("DELETE", "/api/users/1", JSON, ""),
            ("POST", "/api/users/1/password", JSON, password.as_str()),
            ("POST", "/register", FORM, form.as_str()),
        ] {
            let (status, body) = send(&e, method, uri, cookie, kind, body).await;
            assert_eq!(status, 403, "{method} {uri}: {body}");
        }
    }
    assert_eq!(users(&e).await.len(), 3);
}

#[tokio::test]
async fn the_add_form_gets_a_redirect_or_a_page_with_the_reason() {
    let e = env();
    for (name, second, reason) in [
        ("no spaces", PASSWORD, "Username must be"),
        ("owner", PASSWORD, "Username already taken"),
        ("casey", "something-else", "Passwords do not match"),
    ] {
        let form = format!("username={name}&password={PASSWORD}&password_confirm={second}");
        let (status, page) = send(&e, "POST", "/register", &e.owner, FORM, &form).await;
        assert_eq!(status, 400, "{name}");
        let shown = page
            .split(r#"<div class="auth-error">"#)
            .nth(1)
            .expect(name);
        assert!(
            shown.starts_with(reason),
            "{name}: {}",
            shown.get(..80).unwrap_or(shown)
        );
    }
    let form = format!("username=casey&password={PASSWORD}&password_confirm={PASSWORD}");
    let (status, _) = send(&e, "POST", "/register", &e.owner, FORM, &form).await;
    assert_eq!(status, 303);
    let added = users(&e).await.pop().unwrap();
    assert_eq!((added.1.as_str(), added.2.as_str()), ("casey", "viewer"));
}

#[tokio::test]
async fn an_owner_makes_a_second_owner_and_can_hand_over() {
    let e = env();
    // Without the own password the server asks for it, and the page sends the change again.
    let ask = json!({"role": "owner"}).to_string();
    let (status, body) = send(&e, "PATCH", "/api/users/2", &e.owner, JSON, &ask).await;
    assert_eq!(status, 403);
    assert!(body.contains("step_up_required"), "{body}");
    let confirmed = json!({"role": "owner", "step_up_password": PASSWORD}).to_string();
    let (status, body) = send(&e, "PATCH", "/api/users/2", &e.owner, JSON, &confirmed).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(users(&e).await[1].2, "owner");

    // Nobody demotes or deletes their own account, so one owner always stays.
    let demote = json!({"role": "viewer"}).to_string();
    let (status, _) = send(&e, "PATCH", "/api/users/1", &e.owner, JSON, &demote).await;
    assert_eq!(status, 400);
    let (status, _) = send(&e, "DELETE", "/api/users/1", &e.owner, JSON, "").await;
    assert_eq!(status, 400);
    let (status, _) = send(&e, "DELETE", "/api/users/2", &e.owner, JSON, "").await;
    assert_eq!(status, 200);
    assert_eq!(users(&e).await.len(), 2);
}
