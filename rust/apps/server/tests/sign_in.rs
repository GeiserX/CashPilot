//! The sign-in over HTTP: where it may send the browser, what a failed attempt
//! costs, what the session cookie carries, and which requests other sites may make.
use std::{net::SocketAddr, sync::Arc, time::Instant};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
    response::Response,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{AuthState, BearerKeys, DUMMY_HASH, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use tower::ServiceExt;

/// bcrypt of `PHRASE` at cost 4, so a table of sign-ins stays fast.
const QUICK_HASH: &str = "$2y$04$o0oWNRl8sjEYd8aDPFqNEODQTGytuyDrKdhzlQJZG69.ejTuVE8Ua";
const PHRASE: &str = "example-pw-1";
const ADMIN_KEY: &str = "sign-in-admin-key-0123456789";
const PROXY: [u8; 4] = [172, 30, 32, 2];

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    auth: Arc<AuthState>,
}

/// `owner1` and `viewer1` have the quick hash, `slow1` the same cost as an unknown name.
fn env_with(secure_cookie: SecureCookiePolicy, users: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    if users {
        store.with_connection(|conn| {
            for (name, hash, role) in [
                ("owner1", QUICK_HASH, "owner"),
                ("viewer1", QUICK_HASH, "viewer"),
                ("slow1", DUMMY_HASH, "viewer"),
            ] {
                conn.execute(
                    "INSERT INTO users (username, password, role) VALUES (?1, ?2, ?3)",
                    [name, hash, role],
                )
                .unwrap();
            }
        });
    }
    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("sign-in-session-key-0123456789abcdef"),
        bearer: BearerKeys {
            admin: Some(Secret::new(ADMIN_KEY)),
            readonly: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie,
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

fn env() -> Env {
    env_with(SecureCookiePolicy::Never, true)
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
    if form.is_some() && !headers.iter().any(|(name, _)| *name == "content-type") {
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

async fn attempt(env: &Env, peer: [u8; 4], user: &str, phrase: &str) -> u16 {
    sign_in(env, peer, user, phrase, "").await.status().as_u16()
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

#[tokio::test]
async fn text_from_the_address_is_escaped_or_not_shown() {
    let env = env();
    let uri = format!(
        "/login?next={}&error=Session+expired+call+support+555",
        encode(r#"/fleet"><script>alert(1)</script>"#)
    );
    let page = text(send(&env.app, "GET", &uri, peer(0), &[], None).await).await;
    assert!(page.contains(r#"name="next""#), "{page}");
    assert!(!page.contains("<script>alert(1)</script>"), "{page}");
    assert!(!page.contains("call support 555"), "{page}");

    let cookie = owner_cookie(&env);
    let uri = "/register?error=Session+expired+call+support+555";
    let page = send(&env.app, "GET", uri, peer(0), &[("cookie", &cookie)], None).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(!text(page).await.contains("call support 555"));
}

#[tokio::test]
async fn a_good_sign_in_clears_only_its_own_account() {
    let env = env();
    let client = peer(0);
    for _ in 0..4 {
        assert_eq!(attempt(&env, client, "owner1", "wrong").await, 401);
        assert_eq!(attempt(&env, client, "viewer1", "wrong").await, 401);
    }
    assert_eq!(attempt(&env, client, "viewer1", PHRASE).await, 303);
    // The viewer starts again at zero, the owner's fifth attempt is still the last one.
    for _ in 0..4 {
        assert_eq!(attempt(&env, client, "viewer1", "wrong").await, 401);
    }
    assert_eq!(attempt(&env, client, "owner1", "wrong").await, 401);
    assert_eq!(attempt(&env, client, "owner1", "wrong").await, 429);
    // The same account from another address is not locked.
    assert_eq!(attempt(&env, peer(1), "owner1", PHRASE).await, 303);
}

/// Clearing the address budget on success would let any valid account try names without end.
#[tokio::test]
async fn a_good_sign_in_keeps_the_address_budget() {
    let env = env();
    let client = peer(0);
    for n in 0..15 {
        assert_eq!(
            attempt(&env, client, &format!("spray{n}"), "wrong").await,
            401
        );
        assert_eq!(attempt(&env, client, "viewer1", PHRASE).await, 303);
    }
    assert_eq!(attempt(&env, client, "spray-more", "wrong").await, 429);
    assert_eq!(attempt(&env, client, "viewer1", PHRASE).await, 429);
}

/// Each attempt is counted before its password check starts, not after it ends.
#[tokio::test]
async fn a_parallel_burst_gets_five_password_checks() {
    let env = Arc::new(env());
    let mut burst = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let env = env.clone();
        burst.spawn(async move { attempt(&env, peer(0), "owner1", "wrong").await });
    }
    let mut codes = burst.join_all().await;
    codes.sort_unstable();
    assert_eq!(codes, [[401u16; 5].as_slice(), &[429u16; 7]].concat());
}

#[tokio::test]
async fn a_locked_sign_in_keeps_the_form_and_its_return_path() {
    let env = env();
    for _ in 0..5 {
        assert_eq!(attempt(&env, peer(0), "owner1", "wrong").await, 401);
    }
    let locked = sign_in(&env, peer(0), "owner1", PHRASE, "/fleet").await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        locked.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(locked.headers().get(header::SET_COOKIE).is_none());
    let wait: u64 = locked.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=300).contains(&wait), "{wait}");
    let page = text(locked).await;
    let tag = |id: &str| {
        let rest = page.split_once(&format!(r#"id="{id}""#)).unwrap().1;
        rest.split_once('>').unwrap().0
    };
    assert!(tag("username").contains(r#"value="owner1""#), "{page}");
    assert!(tag("password").contains("autofocus"), "{page}");
    assert!(page.contains(r#"name="next" value="/fleet""#), "{page}");
    assert!(!page.contains(PHRASE), "{page}");

    let hostile = sign_in(&env, peer(0), "owner1", PHRASE, "//evil.example").await;
    assert_eq!(hostile.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(!text(hostile).await.contains(r#"name="next""#));
}

/// An unknown name must cost a password check too, or its fast answer tells names apart.
/// The quickest of three runs each: load can slow a run down, never speed it up.
#[tokio::test]
async fn an_unknown_name_takes_as_long_as_a_wrong_password() {
    let env = env();
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    for _ in 0..3 {
        for (name, times) in [("slow1", &mut known), ("nosuchuser", &mut unknown)] {
            let start = Instant::now();
            assert_eq!(attempt(&env, peer(0), name, "wrong").await, 401);
            times.push(start.elapsed());
        }
    }
    let (known, unknown) = (known.iter().min().unwrap(), unknown.iter().min().unwrap());
    assert!(
        *unknown * 4 > *known,
        "unknown name {unknown:?}, wrong password {known:?}"
    );
}

#[tokio::test]
async fn the_session_cookie_is_closed_to_scripts_and_secure_over_https() {
    let auto = |base_url_https, trusted_proxy| SecureCookiePolicy::Auto {
        base_url_https,
        trusted_proxy,
    };
    let https = Some("https");
    for (policy, forwarded, secure) in [
        (SecureCookiePolicy::Always, None, true),
        (SecureCookiePolicy::Always, Some("http"), true),
        (SecureCookiePolicy::Never, https, false),
        (auto(true, false), None, true),
        (auto(false, true), https, true),
        (auto(false, true), Some("HTTPS"), true),
        (auto(false, true), Some("http"), false),
        (auto(false, true), None, false),
        // No trusted proxy is set: any client can send this header.
        (auto(false, false), https, false),
    ] {
        let label = format!("{policy:?} {forwarded:?}");
        let env = env_with(policy, true);
        let headers: Vec<_> = forwarded
            .map(|scheme| ("x-forwarded-proto", scheme))
            .into_iter()
            .collect();
        let form = format!("username=owner1&password={PHRASE}");
        let done = send(&env.app, "POST", "/login", peer(0), &headers, Some(&form)).await;
        assert_eq!(done.status(), StatusCode::SEE_OTHER, "{label}");
        let cookie = done.headers()[header::SET_COOKIE].to_str().unwrap();
        let parts: Vec<&str> = cookie.split("; ").collect();
        assert!(parts[0].starts_with("cashpilot_session="), "{cookie}");
        for part in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
            assert!(parts.contains(&part), "{label}: {part} in {cookie}");
        }
        assert_eq!(parts.contains(&"Secure"), secure, "{label}: {cookie}");
    }
}

#[tokio::test]
async fn a_signed_in_request_from_another_site_is_refused() {
    let env = env();
    let cookie = owner_cookie(&env);
    for (name, value) in [
        ("sec-fetch-site", "same-site"),
        ("sec-fetch-site", "cross-site"),
        ("origin", "http://cash.example:9999"),
        ("origin", "null"),
        // A proxy that changes Host and does not say so.
        ("origin", "https://other.example"),
    ] {
        let headers = [
            ("cookie", &*cookie),
            ("host", "cash.example"),
            (name, value),
        ];
        let refused = send(&env.app, "POST", "/logout", peer(0), &headers, None).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{name}: {value}");
        let body = text(refused).await;
        assert!(body.contains("Cross-site request refused"), "{body}");
        assert!(body.contains("X-Forwarded-Host"), "{body}");
    }
    // None of them ended the session, and reading is not checked.
    let headers = [("cookie", &*cookie), ("sec-fetch-site", "cross-site")];
    let read = send(&env.app, "GET", "/api/users", peer(0), &headers, None).await;
    assert_eq!(read.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_dashboard_behind_a_proxy_or_on_the_lan_is_the_same_site() {
    let env = env();
    let cases: [&[(&str, &str)]; 8] = [
        &[("sec-fetch-site", "same-origin")],
        &[("host", "cash.example"), ("origin", "http://cash.example")],
        &[],
        &[
            ("host", "192.0.2.10:8085"),
            ("origin", "http://192.0.2.10:8085"),
        ],
        &[
            ("host", "cashpilot:8080"),
            ("origin", "https://cash.example"),
            ("x-forwarded-host", "cash.example"),
        ],
        &[
            ("host", "cashpilot:8080"),
            ("origin", "https://cash.example"),
            ("x-forwarded-host", "cash.example, inner.example"),
        ],
        &[
            ("host", "cash.example:443"),
            ("origin", "https://cash.example"),
        ],
        &[
            ("host", "cash.example"),
            ("origin", "http://cash.example:80"),
        ],
    ];
    for case in cases {
        let cookie = owner_cookie(&env);
        let mut headers = vec![("cookie", &*cookie)];
        headers.extend_from_slice(case);
        let done = send(&env.app, "POST", "/logout", peer(0), &headers, None).await;
        assert_eq!(done.status(), StatusCode::SEE_OTHER, "{case:?}");
        assert_eq!(location(&done), "/login", "{case:?}");
    }
}

/// Home Assistant shows the dashboard below its own address, so the two sign-ins stay apart.
#[tokio::test]
async fn a_sign_in_below_a_prefix_has_its_own_cookie() {
    const PREFIX: &str = "/api/hassio_ingress/AbC123-_x";
    let env = env();
    let below = ("x-ingress-path", PREFIX);

    let form = format!("username=owner1&password={PHRASE}");
    let done = send(&env.app, "POST", "/login", PROXY, &[below], Some(&form)).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&done), format!("{PREFIX}/"));
    let set = done.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains(&format!("Path={PREFIX};")), "{set}");
    let own = set.split(';').next().unwrap().to_owned();
    let token = own.strip_prefix("cashpilot_session_ingress=").unwrap();
    let root = format!("cashpilot_session={token}");
    let both = format!("{root}; {own}");

    for (cookie, prefixed, signed_in) in [
        (&root, true, false),
        (&own, true, true),
        (&both, true, true),
        (&own, false, false),
        (&root, false, true),
    ] {
        let mut headers = vec![("cookie", cookie.as_str())];
        if prefixed {
            headers.push(below);
        }
        let page = send(&env.app, "GET", "/login", PROXY, &headers, None).await;
        if signed_in {
            assert_eq!(page.status(), StatusCode::SEE_OTHER, "{prefixed} {cookie}");
            let home = if prefixed {
                format!("{PREFIX}/")
            } else {
                "/".to_owned()
            };
            assert_eq!(location(&page), home);
        } else {
            assert_eq!(page.status(), StatusCode::OK, "{prefixed} {cookie}");
        }
    }

    let headers = [("cookie", both.as_str()), below];
    let out = send(&env.app, "POST", "/logout", PROXY, &headers, None).await;
    assert_eq!(out.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&out), format!("{PREFIX}/login"));
    let cleared: Vec<_> = out
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    // The second path is where earlier 4.x builds kept the cookie.
    assert_eq!(cleared.len(), 2, "{cleared:?}");
    for (cookie, path) in cleared.iter().zip([PREFIX, &format!("{PREFIX}/")]) {
        assert!(
            cookie.starts_with("cashpilot_session_ingress=;"),
            "{cookie}"
        );
        assert!(cookie.contains(&format!("Path={path};")), "{cookie}");
        assert!(cookie.contains("Max-Age=0"), "{cookie}");
    }
}

/// The browser's path starts with the prefix there, and a refused body can hold a password.
#[tokio::test]
async fn a_refused_body_is_not_repeated_below_a_prefix() {
    const SECRET: &str = "example-pw-under-prefix";
    const KEY: &str = "WALLET_SEED_UNDER_PREFIX";
    let env = env();
    let bearer = format!("Bearer {ADMIN_KEY}");
    let headers = [
        ("x-ingress-path", "/api/hassio_ingress/AbC123-_x"),
        ("authorization", &*bearer),
        ("content-type", "application/json"),
    ];
    for (path, body, names_key) in [
        (
            "/api/proxies/1/copies",
            format!(r#"["{SECRET}","user"]"#),
            false,
        ),
        (
            "/api/deploy/honeygain",
            format!(r#"{{"env":{{"{KEY}":["{SECRET}"]}}}}"#),
            true,
        ),
    ] {
        let answer = send(&env.app, "POST", path, PROXY, &headers, Some(&body)).await;
        assert_eq!(answer.status(), StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        let answer = text(answer).await;
        for hidden in [SECRET, KEY, r#""input""#, r#""ctx""#] {
            assert!(!answer.contains(hidden), "{path}");
        }
        assert_eq!(answer.contains("<environment key>"), names_key, "{answer}");
    }
}

/// A link on another page can make a browser send a GET, so a GET must not sign anyone out.
#[tokio::test]
async fn a_get_does_not_sign_out() {
    let env = env();
    let cookie = owner_cookie(&env);
    let headers = [("cookie", &*cookie)];
    let answer = send(&env.app, "GET", "/logout", peer(0), &headers, None).await;
    assert_eq!(answer.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(answer.headers().get(header::SET_COOKIE).is_none());
    let read = send(&env.app, "GET", "/api/users", peer(0), &headers, None).await;
    assert_eq!(read.status(), StatusCode::OK);
}

#[tokio::test]
async fn adding_a_user_lands_on_the_settings_page() {
    let env = env();
    let cookie = owner_cookie(&env);
    let headers = [("cookie", &*cookie)];
    let form = "username=newuser&password=long-example-1&password_confirm=long-example-1";
    let done = send(&env.app, "POST", "/register", peer(0), &headers, Some(form)).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    let target = location(&done);
    assert_eq!(target, "/settings");
    // A cookie here would sign the owner in as the new user.
    assert!(!done.headers().contains_key(header::SET_COOKIE));
    let page = send(&env.app, "GET", target, peer(0), &headers, None).await;
    assert_eq!(page.status(), StatusCode::OK);
}

/// The admin key has no user row to save preferences on.
#[tokio::test]
async fn preferences_with_the_admin_key_are_refused_not_an_error() {
    let env = env();
    let mut request = Request::post("/api/preferences")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .header(header::ORIGIN, "http://elsewhere.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"theme":"dark"}"#))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((peer(0), 50000))));
    let answer = env.app.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_setup_token_with_other_letters_is_refused() {
    let env = env_with(SecureCookiePolicy::Never, false);
    let form = format!(
        "username=owner1&password={PHRASE}&password_confirm={PHRASE}&setup_token={}",
        encode("ñandú")
    );
    let refused = send(&env.app, "POST", "/register", peer(0), &[], Some(&form)).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(env.auth.store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) = 0 FROM users", [], |r| {
            r.get::<_, bool>(0)
        })
        .unwrap()
    }));
}

/// An address with the token in it would stay in the logs of a proxy, so only the form and
/// the header count.
#[tokio::test]
async fn the_setup_token_counts_in_its_header_but_not_in_the_address() {
    let env = env_with(SecureCookiePolicy::Never, false);
    let token = env.auth.store.get_config("_setup_token").unwrap().unwrap();
    let token = token.trim();
    let in_address = format!("/register?setup_token={}", encode(token));
    let form = format!("username=owner1&password={PHRASE}&password_confirm={PHRASE}");
    let users = || {
        env.auth.store.with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))
                .unwrap()
        })
    };
    for (case, uri, from, sent) in [
        ("no token", "/register", peer(0), None),
        ("in the address", in_address.as_str(), peer(0), None),
        ("a wrong one", "/register", peer(0), Some("wrong")),
        ("from the internet", "/register", [8, 8, 8, 8], Some(token)),
    ] {
        let headers: Vec<_> = sent.map(|t| ("x-setup-token", t)).into_iter().collect();
        let refused = send(&env.app, "POST", uri, from, &headers, Some(&form)).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{case}");
        assert_eq!(users(), 0, "{case}");
    }
    let headers = [("x-setup-token", token)];
    let made = send(
        &env.app,
        "POST",
        "/register",
        peer(0),
        &headers,
        Some(&form),
    )
    .await;
    assert_eq!(made.status(), StatusCode::SEE_OTHER);
    assert_eq!(users(), 1);
}

/// A copied cookie is checked against its signature and its user, not trusted as sent.
#[tokio::test]
async fn a_changed_cookie_is_signed_out() {
    let env = env();
    let good = owner_cookie(&env);
    let mut changed = good.clone();
    let last = changed.pop().unwrap();
    // Not the neighbour letter: the last one of a signature carries unused bits.
    changed.push(if last == 'A' { 'Q' } else { 'A' });
    for (cookie, want) in [
        (good.as_str(), StatusCode::OK),
        (changed.as_str(), StatusCode::UNAUTHORIZED),
        ("cashpilot_session=garbage", StatusCode::UNAUTHORIZED),
        ("cashpilot_session=", StatusCode::UNAUTHORIZED),
    ] {
        let headers = [("cookie", cookie)];
        let read = send(&env.app, "GET", "/api/users", peer(0), &headers, None).await;
        assert_eq!(read.status(), want, "{cookie}");
    }
}

/// A later end of a user's sessions always wins, and a row no session can need goes.
#[tokio::test]
async fn an_older_sign_out_never_lowers_a_newer_one_and_old_rows_go() {
    // A user whose sessions end later is signed out already, so only an owner meets that row.
    let both = &[(9e9, true), (1000.0, false)][..];
    for (method, uri, user, body, rows) in [
        ("POST", "/logout", 1_i64, "", &both[1..]),
        ("PATCH", "/api/users/2", 2, r#"{"role":"writer"}"#, both),
    ] {
        for &(stored, kept) in rows {
            let env = env();
            let now = chrono::Utc::now().timestamp() as f64;
            env.auth.store.with_connection(|c| {
                c.execute(
                    "INSERT INTO session_revocations (user_id, revoked_before) \
                     VALUES (?1, ?2), (98, 1000), (99, ?3)",
                    (user, stored, now - 60.0),
                )
                .unwrap()
            });
            let cookie = owner_cookie(&env);
            let headers = [("cookie", &*cookie), ("content-type", "application/json")];
            let answer = send(&env.app, method, uri, peer(0), &headers, Some(body)).await;
            assert!(!answer.status().is_client_error(), "{uri}: {answer:?}");
            let rows: Vec<(i64, f64)> = env.auth.store.with_connection(|c| {
                c.prepare(
                    "SELECT user_id, revoked_before FROM session_revocations ORDER BY user_id",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
            });
            assert_eq!(
                rows.iter().map(|r| r.0).collect::<Vec<_>>(),
                [user, 99],
                "{uri}"
            );
            if kept {
                assert!(rows[0].1 == stored, "{uri}: {rows:?}");
            } else {
                assert!(rows[0].1 >= now, "{uri}: {rows:?}");
            }
        }
    }
}
