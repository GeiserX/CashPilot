//! The sign-in over HTTP: where it may send the browser.
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
    response::Response,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{AuthState, BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use tower::ServiceExt;

/// bcrypt of `PHRASE` at cost 4, so a table of sign-ins stays fast.
const QUICK_HASH: &str = "$2y$04$o0oWNRl8sjEYd8aDPFqNEODQTGytuyDrKdhzlQJZG69.ejTuVE8Ua";
const PHRASE: &str = "example-pw-1";
const PROXY: [u8; 4] = [172, 30, 32, 2];

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    auth: Arc<AuthState>,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner1', ?1, 'owner')",
            [QUICK_HASH],
        )
        .unwrap();
    });
    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("sign-in-session-key-0123456789abcdef"),
        bearer: BearerKeys {
            admin: None,
            readonly: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: vec!["172.30.32.2/32".parse().unwrap()],
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    Env {
        _dir: dir,
        app: routers.ui,
        auth: routers.auth,
    }
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// A different client for each case, so the attempt budgets never mix.
fn peer(n: usize) -> [u8; 4] {
    [10, 20, u8::try_from(n / 250).unwrap(), (n % 250) as u8]
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    peer: [u8; 4],
    headers: &[(&str, &str)],
    form: Option<&str>,
) -> Response {
    let mut request = Request::builder().method(method).uri(uri);
    if form.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request
        .body(Body::from(form.unwrap_or_default().to_owned()))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
    app.clone().oneshot(request).await.unwrap()
}

async fn sign_in(env: &Env, peer: [u8; 4], user: &str, phrase: &str, next: &str) -> Response {
    let form = format!(
        "username={}&password={}&next={}",
        encode(user),
        encode(phrase),
        encode(next)
    );
    send(&env.app, "POST", "/login", peer, &[], Some(&form)).await
}

fn location(response: &Response) -> &str {
    response
        .headers()
        .get(header::LOCATION)
        .expect("a redirect names its target")
        .to_str()
        .unwrap()
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn owner_cookie(env: &Env) -> String {
    let token = env.auth.sessions.create_token(1, "owner1", Role::Owner);
    format!("cashpilot_session={token}")
}

/// Everything that is not a path on this server, and the pages that are no return target.
fn hostile_paths() -> Vec<String> {
    let mut bad: Vec<String> = [
        "https://evil.example/",
        "//evil.example/",
        "///evil.example/",
        "/\\evil.example/",
        "\\\\evil.example",
        "javascript:alert(1)",
        "evil.example",
        "/\r\nSet-Cookie: x=1",
        "/\tevil",
        "/login",
        "/login?next=%2Ffleet",
        "/logout",
        "/register",
        "/onboarding",
        "",
        "//evil.example",
        "/\\evil.example",
        "//user:pass@evil.example/",
        "/%2F%2Fevil.example",
        "/%2f/evil.example",
        "/%5Cevil.example",
        "/%5C%5Cevil.example",
        "/%5C",
        "/fl\teet",
        "/fleet\n/evil",
        "/fleet\u{7f}",
        "/fleet%0d%0aSet-Cookie:%20x=1",
        "/fleet%09",
        "javascript:alert(1)//",
        "JavaScript:alert(1)",
        " //evil.example",
        "\u{a0}//evil.example",
        "/%2fevil.example",
        "/%2F%5Cevil.example",
        "/\r\n//evil.example",
        "/%0d%0a//evil.example",
        "/\0//evil.example",
        // Other letters are encoded, and that must not let any of these through.
        "//añil.example/",
        "/\\añil.example",
        "/%5Cañil.example",
        "/añil\r\nSet-Cookie: x=1",
        "/añil%0d%0aSet-Cookie:%20x=1",
    ]
    .map(str::to_owned)
    .into();
    bad.push(format!("/{}", "a".repeat(600)));
    bad.push(format!("/fleet?{}", "a".repeat(5000)));
    // One byte over the limit. `local_paths` has the longest one that is followed.
    bad.push(format!("/{}", "a".repeat(512)));
    bad
}

fn local_paths() -> Vec<String> {
    let mut good: Vec<String> = [
        "/fleet",
        "/catalog?service=honeygain",
        "/settings?tab=a%2Fb",
        "/settings#set-notifications",
        "/?view=week",
        "/api/docs",
    ]
    .map(str::to_owned)
    .into();
    good.push(format!("/fleet/{}", "a".repeat(400)));
    good.push(format!("/{}", "a".repeat(511)));
    good
}

#[tokio::test]
async fn a_hostile_return_path_lands_on_the_dashboard() {
    let env = env();
    let cookie = owner_cookie(&env);
    for (n, bad) in hostile_paths().iter().enumerate() {
        let uri = format!("/login?next={}", encode(bad));
        let client = peer(n);

        let page = send(&env.app, "GET", &uri, client, &[], None).await;
        assert_eq!(page.status(), StatusCode::OK, "{bad:?}");
        assert!(!text(page).await.contains(r#"name="next""#), "{bad:?}");

        let refused = sign_in(&env, client, "owner1", "wrong", bad).await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{bad:?}");
        assert!(!text(refused).await.contains(r#"name="next""#), "{bad:?}");

        let signed_in = sign_in(&env, client, "owner1", PHRASE, bad).await;
        assert_eq!(signed_in.status(), StatusCode::SEE_OTHER, "{bad:?}");
        assert_eq!(location(&signed_in), "/", "{bad:?}");

        let again = send(&env.app, "GET", &uri, client, &[("cookie", &cookie)], None).await;
        assert_eq!(again.status(), StatusCode::SEE_OTHER, "{bad:?}");
        assert_eq!(location(&again), "/", "{bad:?}");
    }
}

/// The other half of the list above: a check that refused everything would pass it.
#[tokio::test]
async fn a_path_on_this_server_is_followed() {
    let env = env();
    let cookie = owner_cookie(&env);
    for (n, good) in local_paths().iter().enumerate() {
        let uri = format!("/login?next={}", encode(good));
        let client = peer(n);
        let field = format!(r#"name="next" value="{good}""#);

        let page = text(send(&env.app, "GET", &uri, client, &[], None).await).await;
        assert!(page.contains(&field), "{good}: {page}");
        let refused = text(sign_in(&env, client, "owner1", "wrong", good).await).await;
        assert!(refused.contains(&field), "{good}: {refused}");

        assert_eq!(
            location(&sign_in(&env, client, "owner1", PHRASE, good).await),
            good
        );
        let again = send(&env.app, "GET", &uri, client, &[("cookie", &cookie)], None).await;
        assert_eq!(location(&again), good);
    }
    // Spaces around a local path are dropped. What stays is still a path on this server.
    let padded = sign_in(&env, peer(200), "owner1", PHRASE, " /fleet ").await;
    assert_eq!(location(&padded), "/fleet");
}

/// A Location header holds ASCII only. Without the encoding the redirect had no target
/// and the browser stayed on an empty page after a good sign-in.
#[tokio::test]
async fn a_return_path_with_other_letters_is_percent_encoded() {
    let env = env();
    for (n, (next, want)) in [
        ("/catalog?q=añil", "/catalog?q=a%C3%B1il"),
        ("/añil#日本", "/a%C3%B1il#%E6%97%A5%E6%9C%AC"),
        // What is already encoded is not encoded again, and a lone % stays as it is.
        ("/catalog?q=a%C3%B1il", "/catalog?q=a%C3%B1il"),
        (
            "/catalog?q=%C3%B1%20ñ%2Fx",
            "/catalog?q=%C3%B1%20%C3%B1%2Fx",
        ),
        ("/catalog?q=100%", "/catalog?q=100%"),
    ]
    .into_iter()
    .enumerate()
    {
        let done = sign_in(&env, peer(n), "owner1", PHRASE, next).await;
        assert_eq!(done.status(), StatusCode::SEE_OTHER, "{next}");
        assert_eq!(location(&done), want, "{next}");
    }
}

#[tokio::test]
async fn a_return_path_stays_below_the_prefix_of_a_trusted_proxy() {
    let env = env();
    let prefix = [("x-ingress-path", "/ingress/cash")];
    for (next, want) in [
        ("/fleet", "/ingress/cash/fleet"),
        ("//evil.example", "/ingress/cash/"),
        ("/%5Cevil.example", "/ingress/cash/"),
    ] {
        let form = format!("username=owner1&password={PHRASE}&next={}", encode(next));
        let done = send(&env.app, "POST", "/login", PROXY, &prefix, Some(&form)).await;
        assert_eq!(done.status(), StatusCode::SEE_OTHER, "{next}");
        assert_eq!(location(&done), want, "{next}");
    }
}

#[tokio::test]
async fn a_signed_out_page_never_names_another_site() {
    let env = env();
    for bad in [
        "//evil.example",
        "/%2F%2Fevil.example",
        "/%5Cevil.example",
        "javascript:alert(1)",
    ] {
        let page = format!("/fleet?x={}", encode(bad));
        let moved = send(&env.app, "GET", &page, peer(0), &[], None).await;
        assert_eq!(moved.status(), StatusCode::SEE_OTHER, "{bad}");
        let target = location(&moved);
        assert!(
            target.starts_with("/login?next=%2Ffleet%3Fx%3D"),
            "{target}"
        );
        assert!(!target.contains("//") && !target.contains('\\'), "{target}");
    }
}
