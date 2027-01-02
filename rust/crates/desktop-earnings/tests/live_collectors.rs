//! Integration tests for `LiveCollectorRegistry`, `collect_mysterium`,
//! `legacy_messages`, `Exchange::start_refresh_loop`, and credential scrubbing
//! across all 24 Desktop readers.

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    http::{Method, Uri},
    routing::{get, post},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_desktop_app::{DesktopApp, RecordingEventSink, StartupOptions};
use cashpilot_desktop_earnings::{
    Collected, CollectorRegistry, CredentialChecker, DESKTOP_READER_SLUGS, EarningsApp,
    EarningsDeps, Exchange, FakeEarningsCatalog, LiveCollectorRegistry, ManualClock, RateSource,
    ServiceMeta, account_selector,
    collect::KIND_UNREAD,
    current_message, has_reader, noderead, reader_slugs, scrub_credentials,
    store::save_service_detail,
    testing::{NoRates, fake_engines},
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

async fn spawn_router(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn all_overrides(base: &str) -> EndpointOverrides {
    let mut ov = EndpointOverrides::new();
    for &slug in DESKTOP_READER_SLUGS {
        ov = ov.with_base(slug, base);
    }
    ov = ov.with_base("earnfm_supabase", base);
    ov = ov.with_base("repocket_firebase", base);
    ov = ov.with_base("repocket_refresh", base);
    ov
}

fn make_app_with_registry(
    dir: &std::path::Path,
    registry: Arc<LiveCollectorRegistry>,
    catalog_slugs: &[&str],
) -> (Arc<DesktopApp>, Arc<EarningsApp>, Arc<RecordingEventSink>) {
    let sink = Arc::new(RecordingEventSink::new());
    let app = Arc::new(DesktopApp::new(fake_engines(), sink.clone()));
    let mut opts = StartupOptions::new(dir);
    opts.os_locales = vec!["en-US".to_owned()];
    opts.hostname = "test-host".to_owned();
    app.startup(opts).expect("startup succeeds");

    let metas: Vec<ServiceMeta> = catalog_slugs
        .iter()
        .map(|s| ServiceMeta {
            slug: (*s).to_owned(),
            name: (*s).to_owned(),
            ..ServiceMeta::default()
        })
        .collect();
    let catalog = Arc::new(FakeEarningsCatalog::new(metas));
    let clock = Arc::new(ManualClock::new(1_735_000_000_000));
    let exchange = Arc::new(Exchange::new(Arc::new(NoRates), clock.clone()));
    let earnings = EarningsApp::new(
        Arc::clone(&app),
        EarningsDeps {
            catalog,
            exchange,
            collectors: registry.clone(),
            checker: Some(registry),
            clock,
        },
    );
    (app, earnings, sink)
}

type Fields = BTreeMap<String, String>;
#[derive(serde::Deserialize)]
struct ReaderCase(
    Fields,
    f64,
    String,
    Vec<(String, Fields, serde_json::Value)>,
);

fn reader_cases() -> BTreeMap<String, ReaderCase> {
    serde_json::from_str(include_str!("fixtures/readers.json")).unwrap()
}

fn local_creds(mut creds: Fields, base: &str) -> Fields {
    if let Some(url) = creds.get_mut("STORJ_API_URL") {
        *url = base.into();
    }
    creds
}

#[tokio::test]
async fn all_24_collectors_happy_path_with_desktop_keys() {
    let cases = reader_cases();
    assert_eq!(cases.len(), 24);
    assert_eq!(cases.keys().cloned().collect::<Vec<_>>(), reader_slugs());
    let mut failures = Vec::new();
    for (slug, ReaderCase(creds, amount, coin, requests)) in cases {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let capture = seen.clone();
        let replies: Vec<_> = requests.iter().map(|r| r.2.clone()).collect();
        let base = spawn_router(Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
                let mut log = capture.lock().unwrap();
                let reply = replies.get(log.len()).cloned().unwrap_or_default();
                let cookie = match uri.path() {
                    "/dashboard/api/sec/rotate_xsrf" => "xsrf-token=mock-rotated",
                    "/auth/login" => "ipaycsrf=mock-csrf",
                    _ => "mock-session=issued",
                };
                log.push((method, uri, headers, body));
                async move {
                    (
                        [("set-cookie", cookie)],
                        reply
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| reply.to_string()),
                    )
                }
            },
        ))
        .await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        assert!(reg.supports(&slug));
        let creds = local_creds(creds, &base);
        let result = reg.collect(&slug, &creds, CancellationToken::new()).await;
        if !matches!(&result,Ok(r) if r.balance==amount && r.currency==coin && r.platform==slug) {
            failures.push(format!("{slug} expected {amount} {coin}, got {result:?}"));
            continue;
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), requests.len(), "{slug}");
        for ((method, uri, headers, body), (path, expected, _)) in seen.iter().zip(requests) {
            let target = if path.contains('?') {
                uri.path_and_query().unwrap().as_str()
            } else {
                uri.path()
            };
            assert_eq!(format!("{method} {target}"), path, "{slug}");
            for (name, value) in expected {
                let actual = headers[&name].to_str().unwrap();
                if name == "cookie" {
                    assert!(actual.split("; ").any(|c| c == value), "{slug}");
                } else if name == "apikey" {
                    assert_eq!(
                        actual,
                        cashpilot_collectors_live::providers::earnfm::SUPABASE_ANON_KEY
                    );
                } else {
                    assert_eq!(actual, value, "{slug}");
                }
            }
            if method == Method::POST && slug != "proxyrack" {
                let login: serde_json::Value = serde_json::from_str(body).unwrap();
                assert_eq!(login["email"], "mock-user", "{slug}");
                assert_eq!(login["password"], "mock-pass", "{slug}");
            }
        }
        if slug == "2miners-etc" {
            let selector = account_selector(&slug, &creds);
            assert!(!selector.is_empty() && !selector.contains(&creds["TWOMINERS_ETC_ADDRESS"]));
            assert_eq!(result.unwrap().pool_address_hash, selector);
        }
        if slug == "earnapp" {
            assert_eq!(reg.devices().unlinked(&slug), vec!["mock-node"]);
        }
        if slug == "proxyrack" {
            assert!(reg.devices().unlinked(&slug).is_empty());
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    let reg =
        LiveCollectorRegistry::new(HttpClient::default(), all_overrides("http://127.0.0.1:1"));
    assert!(!reg.supports("unknown-service"));
    let cancel = CancellationToken::new();
    // Invalid pool address -> rejected before hitting network (no address in error).
    let bad_addr = "not-a-valid-evm-address-MARKER99";
    let bad_err = reg
        .collect(
            "2miners-etc",
            &BTreeMap::from([("TWOMINERS_ETC_ADDRESS".to_owned(), bad_addr.to_owned())]),
            cancel,
        )
        .await
        .expect_err("invalid address must fail");
    assert!(
        !bad_err.message.contains(bad_addr),
        "pool error must never include raw address: {}",
        bad_err.message
    );
}

/// The field types were checked against a real account on 2026-12-30: the amounts are text, a
/// node that earned nothing has an empty list, and `lifetimeEarnings` is null. The values are
/// invented. An amount that cannot be read is `null`, not 0, and so is a sum with one in it.
#[tokio::test]
async fn mysterium_amounts_as_text_are_read_and_unreadable_ones_are_unknown() {
    let life =
        |v: serde_json::Value| json!({"totalEther": v, "settledEther": v, "unsettledEther": v});
    let account = json!({"nodes": [
        // What the provider sends today.
        {"identity": "0xa1", "lifetimeEarnings": null, "earnings": [
            {"service": "wireguard", "etherAmount": "1.25"},
            {"service": "scraping", "etherAmount": "0.5000004"}]},
        {"identity": "0xa2", "lifetimeEarnings": null, "earnings": []},
        // The same, and this computer reads the node itself.
        {"identity": "0xa3", "lifetimeEarnings": null, "earnings": [{"etherAmount": "1.75"}]},
        // Other forms.
        {"identity": "0xa4", "lifetimeEarnings": life(json!(10.5)), "earnings": [
            {"etherAmount": 1.25}, {"etherAmount": 0.5}]},
        {"identity": "0xa5", "lifetimeEarnings": life(json!("10.5")), "earnings": null},
        {"identity": "0xa6", "lifetimeEarnings": life(json!("n/a")), "earnings": [
            {"etherAmount": "1.25"}, {"etherAmount": "n/a"}]},
        {"identity": "0xa7", "lifetimeEarnings": life(json!("NaN")), "earnings": [
            {"etherAmount": "1.25"}, {"service": "scraping"}]},
        {"identity": "0xa8"},
    ]});
    let router = Router::new()
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "t"})) }),
        )
        .route(
            "/api/v2/node/total-earnings",
            get(|| async { Json(json!({"earningsTotal": "4.25"})) }),
        )
        .route(
            "/api/v2/node",
            get(move || {
                let account = account.clone();
                async move { Json(account) }
            }),
        );
    let base = spawn_router(router).await;
    let creds = BTreeMap::from([
        ("MYSTNODES_EMAIL".to_owned(), "member-alpha".to_owned()),
        ("MYSTNODES_PASSWORD".to_owned(), "marker-pass-01".to_owned()),
    ]);
    let nodes = |answer: &Collected| -> Vec<serde_json::Value> {
        serde_json::from_str(answer.detail.as_deref().unwrap()).unwrap()
    };

    // Of the two nodes of this computer, the account does not name the last one.
    let own = |node: &str| noderead::Reading {
        instance: 1,
        node: node.to_owned(),
        balance: 3.25,
        lifetime: 13.25,
        ..noderead::Reading::default()
    };
    let own = vec![own("0xA3"), own("0xb1")];
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base))
        .with_node_reader(Arc::new(move |_| {
            let own = own.clone();
            Box::pin(async move { Ok(own) })
        }));
    let read = reg.collect("mysterium", &creds, CancellationToken::new());
    let read = nodes(&read.await.unwrap());
    let of = |key: &str| -> Vec<Option<f64>> { read.iter().map(|n| n[key].as_f64()).collect() };
    let (sum, life) = (Some(1.75), Some(10.5));
    assert_eq!(
        of("earnings30dMyst"),
        [sum, Some(0.0), sum, sum, None, None, None, None, None]
    );
    for (key, own) in [
        ("lifetimeMyst", Some(13.25)),
        ("lifetimeSettledMyst", Some(10.0)),
        ("lifetimeUnsettledMyst", Some(3.25)),
    ] {
        assert_eq!(
            of(key),
            [None, None, own, life, life, None, None, None, own],
            "{key}"
        );
    }
    assert!(read[0]["lifetimeMyst"].is_null());

    // The sum of the account can be text too.
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let read = reg.collect("mysterium", &creds, CancellationToken::new());
    assert_eq!(read.await.expect("a sum as text").balance, 4.25);
}

/// What an older version saved has only numbers, and it still reads.
#[test]
fn saved_mysterium_nodes_of_an_older_version_still_read() {
    let old = r#"[{"identity":"0xa1","name":"","localIp":"","country":"","version":"","online":true,"earnings30dMyst":1.5,"lifetimeMyst":12.25,"lifetimeSettledMyst":12.0,"lifetimeUnsettledMyst":0.25}]"#;
    let nodes: Vec<cashpilot_desktop_earnings::MystNode> = serde_json::from_str(old).unwrap();
    assert_eq!(nodes[0].earnings30d_myst, Some(1.5));
    assert_eq!(serde_json::to_string(&nodes).unwrap(), old);
}

/// Each HeroMiners pool takes only its own coin's address, asks nothing with another one,
/// and does not repeat the address in the error.
#[tokio::test]
async fn herominers_pools_take_only_their_own_address() {
    let cases = reader_cases();
    let pools = [
        (
            "herominers-kas",
            "HEROMINERS_KAS_ADDRESS",
            "Kaspa address starting with kaspa:",
        ),
        (
            "herominers-prl",
            "HEROMINERS_PRL_ADDRESS",
            "Pearl address starting with prl1",
        ),
        (
            "herominers-quantus",
            "HEROMINERS_QUANTUS_ADDRESS",
            "Quantus address starting with qz",
        ),
    ];
    let reg =
        LiveCollectorRegistry::new(HttpClient::default(), all_overrides("http://127.0.0.1:1"));
    for (slug, key, wanted) in pools {
        for (_, other_key, _) in pools {
            let address = pools
                .iter()
                .find(|pool| pool.1 == other_key)
                .map(|pool| cases[pool.0].0[other_key].clone())
                .unwrap();
            let creds = BTreeMap::from([(key.to_owned(), address.clone())]);
            let err = reg
                .collect(slug, &creds, CancellationToken::new())
                .await
                .unwrap_err();
            // The own address passes the check and only then finds nobody listening.
            let expected = if key == other_key {
                ("Could not read HeroMiners balance".to_owned(), "transient")
            } else {
                (format!("Enter a valid HeroMiners {wanted}"), "auth")
            };
            assert_eq!(
                (err.message, err.kind.as_str()),
                expected,
                "{slug} {other_key}"
            );
        }
    }
}

/// Mysterium prefers local node unsettled earnings over cloud `earningsTotal`,
/// saves `service_details`, reports `KIND_UNREAD` on zero nodes, still saves local
/// readings when cloud `/api/v2/node` fails, and falls back to cloud on `ERR_NOT_DECLARED`.
#[tokio::test]
async fn mysterium_noderead_and_service_details() {
    let fail_nodes = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail_nodes);

    let router = Router::new()
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "my-tok-01"})) }),
        )
        .route(
            "/api/v2/node/total-earnings",
            get(|| async { Json(json!({"earningsTotal": 50.0})) }),
        )
        .route(
            "/api/v2/node",
            get(move || {
                let fail = fail_flag.load(Ordering::SeqCst);
                async move {
                    if fail {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": "down"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "nodes": [
                                {"identity": "0xaaa", "earningsTotal": 50.0, "status": "online"}
                            ]
                        })),
                    )
                }
            }),
        );
    let base = spawn_router(router).await;

    let creds = BTreeMap::from([
        ("MYSTNODES_EMAIL".to_owned(), "member-alpha".to_owned()),
        ("MYSTNODES_PASSWORD".to_owned(), "marker-pass-01".to_owned()),
    ]);

    // 1. Local node unsettled earnings (3.25) wins over cloud earningsTotal (50.0) and is in the detail.
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base))
        .with_node_reader(Arc::new(|_slug| {
            Box::pin(async {
                Ok(vec![noderead::Reading {
                    instance: 1,
                    node: "0xaaa".to_owned(),
                    balance: 3.25,
                    lifetime: 13.25,
                    ..noderead::Reading::default()
                }])
            })
        }));

    let res = reg
        .collect("mysterium", &creds, CancellationToken::new())
        .await
        .expect("mysterium local + cloud");
    assert!((res.balance - 3.25).abs() < 1e-6);
    assert_eq!(res.currency, "MYST");
    let nodes = |answer: &Collected| -> serde_json::Value {
        serde_json::from_str(answer.detail.as_deref().unwrap()).unwrap()
    };
    assert_eq!(nodes(&res).as_array().unwrap().len(), 1);
    assert_eq!(nodes(&res)[0]["lifetimeUnsettledMyst"], 3.25);

    // 2. Cloud `/api/v2/node` fails -> local node readings still succeed and save.
    fail_nodes.store(true, Ordering::SeqCst);
    let res_local_only = reg
        .collect("mysterium", &creds, CancellationToken::new())
        .await
        .expect("local readings must survive cloud /api/v2/node failure");
    assert!((res_local_only.balance - 3.25).abs() < 1e-6);
    assert_eq!(nodes(&res_local_only)[0]["lifetimeUnsettledMyst"], 3.25);

    // 3. `ERR_NOT_DECLARED` (no local reader) -> falls back to cloud earningsTotal (50.0).
    fail_nodes.store(false, Ordering::SeqCst);
    let reg_cloud_only = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let res_cloud = reg_cloud_only
        .collect("mysterium", &creds, CancellationToken::new())
        .await
        .expect("cloud fallback");
    assert!((res_cloud.balance - 50.0).abs() < 1e-6);
    assert_eq!(nodes(&res_cloud)[0]["identity"], "0xaaa");

    // 4. Zero nodes from both local and cloud -> KIND_UNREAD.
    let empty_router = Router::new()
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "my-tok-01"})) }),
        )
        .route(
            "/api/v2/node/total-earnings",
            get(|| async { Json(json!({"earningsTotal": 50.0})) }),
        )
        .route("/api/v2/node", get(|| async { Json(json!({"nodes": []})) }));
    let empty_base = spawn_router(empty_router).await;
    // 4. Zero readable local nodes -> KIND_UNREAD (never falls back to cloud earningsTotal 50.0).
    let reg_empty = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&empty_base))
        .with_node_reader(Arc::new(|_| Box::pin(async { Ok(Vec::new()) })));
    let err = reg_empty
        .collect("mysterium", &creds, CancellationToken::new())
        .await
        .expect_err("zero nodes must fail");
    assert_eq!(err.kind, KIND_UNREAD);

    // Verify store::save_service_detail writes to SQLite service_details.
    let dir = TempDir::new().unwrap();
    let mut store = cashpilot_store_desktop::Store::open(dir.path()).expect("open store");
    store
        .write(|tx| {
            save_service_detail(tx, "mysterium", r#"{"nodes":[]}"#)?;
            Ok(())
        })
        .unwrap();
    let stored: String = store
        .write(|conn| {
            Ok(conn.query_row(
                "SELECT detail FROM service_details WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(stored, r#"{"nodes":[]}"#);
}

/// Desktop IdlePay sends `Referer: base + "/"` and maps 400 verification,
/// 403 login, and 401/403 overview to `shape` -> `CHECK_UNEXPECTED`.
#[tokio::test]
async fn idlepay_shape_and_check_unexpected() {
    let saw_referer = Arc::new(AtomicBool::new(false));
    let saw_referer_ref = Arc::clone(&saw_referer);
    let mode = Arc::new(Mutex::new("403_login".to_owned()));
    let mode_login = Arc::clone(&mode);
    let mode_overview = Arc::clone(&mode);

    let router = Router::new()
        .route(
            "/auth/login",
            get(|| async {
                let mut h = HeaderMap::new();
                h.insert(
                    "set-cookie",
                    "ipaycsrf=csrf-tok-01; Path=/".parse().unwrap(),
                );
                (StatusCode::OK, h, "<html>login</html>")
            }),
        )
        .route(
            "/api/auth/login",
            post(move || {
                let m = mode_login.lock().unwrap().clone();
                async move {
                    match m.as_str() {
                        "403_login" => (
                            StatusCode::FORBIDDEN,
                            HeaderMap::new(),
                            Json(json!({"error": "challenge"})),
                        ),
                        "400_verify" => (
                            StatusCode::BAD_REQUEST,
                            HeaderMap::new(),
                            Json(json!({"message": "email verification required"})),
                        ),
                        _ => {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "set-cookie",
                                "idlepay_session=sess-02; Path=/".parse().unwrap(),
                            );
                            (StatusCode::OK, h, Json(json!({"ok": true})))
                        }
                    }
                }
            }),
        )
        .route(
            "/api/overview",
            get(move |headers: HeaderMap| {
                let saw = Arc::clone(&saw_referer_ref);
                let m = mode_overview.lock().unwrap().clone();
                async move {
                    if headers
                        .get("referer")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|r| r.ends_with('/'))
                    {
                        saw.store(true, Ordering::SeqCst);
                    }
                    if m == "401_overview" {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "session rejected"})),
                        )
                    } else {
                        (StatusCode::OK, Json(json!({"balance_usd": 1.5})))
                    }
                }
            }),
        );

    let base = spawn_router(router).await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let creds = BTreeMap::from([
        ("IDLEPAY_EMAIL".to_owned(), "member-idle".to_owned()),
        ("IDLEPAY_PASSWORD".to_owned(), "marker-idle-01".to_owned()),
    ]);

    for case in ["403_login", "400_verify", "401_overview"] {
        *mode.lock().unwrap() = case.to_owned();
        let err = reg
            .collect("idlepay", &creds, CancellationToken::new())
            .await
            .expect_err(&format!("idlepay {case} must error"));
        assert_eq!(err.kind, "shape", "idlepay {case} must map to kind=shape");

        let check = reg.check_credentials("idlepay", &creds).await;
        assert_eq!(
            check.outcome, "unexpected",
            "idlepay {case} check must map shape -> CHECK_UNEXPECTED"
        );
    }

    assert!(
        saw_referer.load(Ordering::SeqCst),
        "IdlePay login must send Referer: base + '/'"
    );
}

/// IPRoyal `user_disabled` stays visible as its own unclassified message (never `auth`).
#[tokio::test]
async fn iproyal_user_disabled_stays_visible() {
    let router = Router::new().route(
        "/api/v1/users/tokens",
        post(|| async {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": {"code": "user_disabled", "message": "Account disabled"}})),
            )
        }),
    );
    let base = spawn_router(router).await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let creds = BTreeMap::from([
        ("IPROYAL_EMAIL".to_owned(), "member-ipr".to_owned()),
        ("IPROYAL_PASSWORD".to_owned(), "marker-ipr-01".to_owned()),
    ]);
    let err = reg
        .collect("iproyal", &creds, CancellationToken::new())
        .await
        .expect_err("user_disabled must fail");
    assert_eq!(err.kind, "", "user_disabled must remain unclassified");
    assert!(
        err.message.to_ascii_lowercase().contains("disabled"),
        "expected disabled message to stay visible, got: {}",
        err.message
    );
}

/// Bytelixir exact zero limit (all 5 cases):
/// 1. Login page (HTML) refused
/// 2. Missing `/data/balance` field refused
/// 3. Earlier balance > 0 refused when provider returns 0
/// 4. Earlier successful 0 goes the normal way
/// 5. New account (no previous balance) with explicit numeric 0 records `0.0 USD`
#[tokio::test]
async fn bytelixir_exact_zero_limit() {
    let body_mode = Arc::new(Mutex::new("zero".to_owned()));
    let mode_ref = Arc::clone(&body_mode);

    let router = Router::new()
        .route(
            "/api/v1/auth/login",
            post(|| async { Json(json!({"data": {"token": "bx-tok-zero"}})) }),
        )
        .route(
            "/api/v1/user",
            get(move || {
                let m = mode_ref.lock().unwrap().clone();
                async move {
                    match m.as_str() {
                        "login_html" => (
                            StatusCode::OK,
                            [("content-type", "text/html")],
                            "<html><body>Sign in</body></html>".to_owned(),
                        ),
                        "positive" => (
                            StatusCode::OK,
                            [("content-type", "application/json")],
                            json!({"data":{"balance":"1.25"}}).to_string(),
                        ),
                        "missing_field" => (
                            StatusCode::OK,
                            [("content-type", "application/json")],
                            r#"{"data":{"email":"x"}}"#.to_owned(),
                        ),
                        _ => (
                            StatusCode::OK,
                            [("content-type", "application/json")],
                            r#"{"data":{"balance":0}}"#.to_owned(),
                        ),
                    }
                }
            }),
        );
    let base = spawn_router(router).await;
    let creds = BTreeMap::from([(
        "BYTELIXIR_SESSION".to_owned(),
        "bx-session-marker-01".to_owned(),
    )]);

    // Case 1: Login page HTML -> refused even for brand-new account.
    *body_mode.lock().unwrap() = "login_html".to_owned();
    let reg_new = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base))
        .with_previous_balance(Arc::new(|_| Ok(None)));
    assert!(
        reg_new
            .collect("bytelixir", &creds, CancellationToken::new())
            .await
            .is_err(),
        "login HTML must be refused"
    );

    // Case 2: Missing `/data/balance` field -> refused even for brand-new account.
    *body_mode.lock().unwrap() = "missing_field".to_owned();
    assert!(
        reg_new
            .collect("bytelixir", &creds, CancellationToken::new())
            .await
            .is_err(),
        "missing balance field must be refused"
    );

    // Case 3: Earlier balance > 0 -> refused when provider returns 0.
    *body_mode.lock().unwrap() = "zero".to_owned();
    let reg_prev_pos = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base))
        .with_previous_balance(Arc::new(|_| Ok(Some(5.25))));
    assert!(
        reg_prev_pos
            .collect("bytelixir", &creds, CancellationToken::new())
            .await
            .is_err(),
        "zero after earlier positive balance must be refused"
    );

    // Case 4: Earlier successful 0 -> goes normal way (not accepted as brand-new zero).
    let reg_prev_zero = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base))
        .with_previous_balance(Arc::new(|_| Ok(Some(0.0))));
    assert!(
        reg_prev_zero
            .collect("bytelixir", &creds, CancellationToken::new())
            .await
            .is_err(),
        "earlier zero goes normal way (server refuses 0)"
    );

    // Case 5: Brand-new account (`None`) with explicit numeric 0 -> records 0.0 USD.
    let res = reg_new
        .collect("bytelixir", &creds, CancellationToken::new())
        .await
        .expect("brand-new account with explicit 0 balance must succeed");
    assert_eq!(res.balance, 0.0);
    assert_eq!(res.currency, "USD");
    *body_mode.lock().unwrap() = "positive".into();
    for registry in [&reg_new, &reg_prev_zero] {
        assert!(
            registry
                .collect("bytelixir", &creds, CancellationToken::new())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn storj_payouts_and_fallbacks() {
    for (fallback, data, expected) in [
        (true, json!({"estimatedPayout":250}), 2.50),
        (true, json!({"currentMonth":{"diskSpacePayout":300}}), 3.0),
        (
            false,
            json!({"estimatedPayout":250,"currentMonthExpectations":100}),
            2.50,
        ),
        (false, json!({"currentMonthExpectations":120}), 1.20),
        (
            false,
            json!({"currentMonth":{"egressBandwidthPayout":100,"egressRepairAuditPayout":20,"diskSpacePayout":3.45},"estimatedPayout":50}),
            1.2345,
        ),
    ] {
        let primary = data.clone();
        let router = Router::new()
            .route(
                "/api/sno/estimated-payout",
                get(move || async move {
                    (
                        if fallback {
                            StatusCode::INTERNAL_SERVER_ERROR
                        } else {
                            StatusCode::OK
                        },
                        Json(primary),
                    )
                }),
            )
            .route(
                "/api/sno",
                get(move || async move {
                    (
                        if fallback {
                            StatusCode::OK
                        } else {
                            StatusCode::BAD_REQUEST
                        },
                        Json(data),
                    )
                }),
            );
        let base = spawn_router(router).await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        let value = reg
            .collect(
                "storj",
                &BTreeMap::from([("STORJ_API_URL".into(), base)]),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!((value.balance, value.currency.as_str()), (expected, "USD"));
    }
}

async fn storj_rejects_shape(body: serde_json::Value) {
    let base = spawn_router(Router::new().fallback(move || async move { Json(body) })).await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let err = reg
        .collect("storj", &Fields::new(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "shape", "{err:?}");
}

#[tokio::test]
async fn storj_empty_response() {
    storj_rejects_shape(json!({})).await;
}

#[tokio::test]
async fn storj_empty_month() {
    storj_rejects_shape(json!({"currentMonth":{}})).await;
}

#[tokio::test]
async fn storj_renamed_fields() {
    storj_rejects_shape(json!({"currentMonth":{"newPayout":123},"estimatedPayout":250})).await;
    storj_rejects_shape(json!({"estimatedPayoutTotal":123})).await;
}

#[tokio::test]
async fn storj_text_payout() {
    storj_rejects_shape(
        json!({"currentMonth":{"diskSpacePayout":"50","egressBandwidthPayout":100}}),
    )
    .await;
}

#[tokio::test]
async fn storj_null_payout() {
    storj_rejects_shape(json!({"estimatedPayout":null,"currentMonthExpectations":75})).await;
}

#[tokio::test]
async fn storj_null_month() {
    storj_rejects_shape(
        json!({"currentMonth":null,"estimatedPayout":0,"currentMonthExpectations":75}),
    )
    .await;
}

#[tokio::test]
async fn storj_zero_precedes_expectations() {
    let (kind, error, balance) = storj_saved_balance(
        json!({"estimatedPayout":0,"currentMonthExpectations":75}),
        false,
    )
    .await;
    assert!(error.is_empty() && kind.is_empty(), "{error}");
    assert_eq!(balance, 0.0);
}

#[tokio::test]
async fn storj_unknown_fallback_payout() {
    let base = spawn_router(Router::new().route(
        "/api/sno",
        get(|| async { Json(json!({"estimatedPayoutTotal":123})) }),
    ))
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let err = reg
        .collect("storj", &Fields::new(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "shape", "{err:?}");
}

async fn storj_saved_balance(next: serde_json::Value, two_nodes: bool) -> (String, String, f64) {
    let first = Arc::new(AtomicBool::new(true));
    let base = spawn_router(
        Router::new()
            .route(
                "/one/api/sno/estimated-payout",
                get(|| async { Json(json!({"estimatedPayout":100})) }),
            )
            .route(
                "/api/sno/estimated-payout",
                get(move || {
                    let data = if first.swap(false, Ordering::SeqCst) {
                        json!({"estimatedPayout":250})
                    } else {
                        next.clone()
                    };
                    async move { Json(data) }
                }),
            ),
    )
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let dir = TempDir::new().unwrap();
    let (app, earnings, _) = make_app_with_registry(dir.path(), Arc::new(reg), &["storj"]);
    let urls = if two_nodes {
        format!("{base}/one,{base}")
    } else {
        base
    };
    app.save_credentials("storj", &Fields::from([("STORJ_API_URL".into(), urls)]))
        .unwrap();
    let old = earnings.collect_service("storj").await.unwrap();
    assert!(old.error.is_empty(), "{}", old.error);
    assert_eq!(old.balance, if two_nodes { 3.5 } else { 2.5 });
    let rec = earnings.collect_service("storj").await.unwrap();
    let saved = app
        .with_store(|store| {
            cashpilot_desktop_earnings::store::latest_successful_earning(
                store.connection(),
                "storj",
                None,
            )
            .unwrap()
            .unwrap()
            .balance
        })
        .unwrap();
    (rec.error_kind, rec.error, saved)
}

#[tokio::test]
async fn storj_bad_node_keeps_previous_total() {
    let (kind, error, balance) = storj_saved_balance(json!({"currentMonth":{}}), true).await;
    assert_eq!((kind.as_str(), balance), ("shape", 3.5));
    assert!(error.contains("node 2"), "{error}");
}

#[tokio::test]
async fn storj_reported_zero_is_saved() {
    let (kind, error, balance) =
        storj_saved_balance(json!({"currentMonth":{"diskSpacePayout":0}}), false).await;
    assert!(error.is_empty() && kind.is_empty(), "{error}");
    assert_eq!(balance, 0.0);
}

#[tokio::test]
async fn storj_sums_unique_nodes_or_names_the_failure() {
    let base = spawn_router(
        Router::new()
            .route(
                "/api/sno/estimated-payout",
                get(|| async { Json(json!({"estimatedPayout":123.45})) }),
            )
            .route(
                "/other/api/sno/estimated-payout",
                get(|| async { "bad json" }),
            )
            .route(
                "/other/api/sno",
                get(|| async { Json(json!({"currentMonthExpectations":100})) }),
            ),
    )
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let mut creds = BTreeMap::from([(
        "STORJ_API_URL".into(),
        format!("{base}, {base}/, {base}/other"),
    )]);
    assert_eq!(
        reg.collect("storj", &creds, CancellationToken::new())
            .await
            .unwrap()
            .balance,
        2.2345
    );
    creds.insert("STORJ_API_URL".into(), format!("{base},{base}/offline"));
    let err = reg
        .collect("storj", &creds, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.message.contains("node 2"), "{err:?}");
    let failed = spawn_router(Router::new()).await;
    creds.insert("STORJ_API_URL".into(), format!("{base},{failed}"));
    let err = reg
        .collect("storj", &creds, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.message.contains(&failed), "{err:?}");
}

#[tokio::test]
async fn no_secret_email_address_or_token_in_any_error_for_all_24() {
    for (slug, ReaderCase(creds, ..)) in reader_cases() {
        let contacted = Arc::new(AtomicBool::new(false));
        let seen = contacted.clone();
        let base = spawn_router(
            Router::new().fallback(move |headers: HeaderMap, body: String| {
                seen.store(true, Ordering::SeqCst);
                async move { (StatusCode::FORBIDDEN, format!("{headers:?} {body}")) }
            }),
        )
        .await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        let creds = local_creds(creds, &base);
        let err = reg
            .collect(&slug, &creds, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(contacted.load(Ordering::SeqCst), "{slug}");
        for value in creds.values() {
            assert!(!err.message.contains(value), "{slug}: {err:?}");
        }
    }
}

#[test]
fn secret_forms_are_removed() {
    let creds = Fields::from([("EARNAPP_OAUTH_TOKEN".into(), "Mock+Value/X".into())]);
    for form in [
        "Mock+Value/X",
        "Mock%2bValue%2fX",
        "Mock%2BValue%2FX",
        "MOCK+VALUE/X",
        "TW9jaytWYWx1ZS9Y",
    ] {
        assert_eq!(scrub_credentials(form, &creds), "REDACTED", "{form}");
    }
}

#[tokio::test]
async fn secret_echo_cannot_reach_store_or_events() {
    let base=spawn_router(Router::new()
        .route("/dashboard/api/sec/rotate_xsrf",get(||async { [("set-cookie","xsrf-token=mock-rotated")] }))
        .route("/dashboard/api/money",get(|headers:HeaderMap|async move{
            assert_eq!(headers["xsrf-token"],"mock-rotated");
            Json(json!({"error":"bad Mock+Value/X Mock%2BValue%2FX Mock%2bValue%2fX mock-rotated Mock+Val TW9jaytWYWx1ZS9Y"}))
        }))).await;
    let reg = Arc::new(LiveCollectorRegistry::new(
        HttpClient::default(),
        all_overrides(&base),
    ));
    let dir = TempDir::new().unwrap();
    let (app, earnings, sink) = make_app_with_registry(dir.path(), reg.clone(), &["earnapp"]);
    let creds = Fields::from([("EARNAPP_OAUTH_TOKEN".into(), "Mock+Value/X".into())]);
    app.save_credentials("earnapp", &creds).unwrap();
    let err = reg
        .collect("earnapp", &creds, CancellationToken::new())
        .await
        .unwrap_err();
    earnings.collect_service("earnapp").await.unwrap();
    let saved: String = app
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT error FROM earnings WHERE platform='earnapp'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert!(!sink.events().iter().any(|e| e.name() == "app:error"));
    app.with_store(|s|s.connection().execute_batch("CREATE TRIGGER reject BEFORE INSERT ON earnings BEGIN SELECT RAISE(ABORT,'failed Mock%2bValue%2fX'); END").unwrap()).unwrap();
    earnings.collect_service("earnapp").await.unwrap_err();
    let events = sink.events();
    assert!(events.iter().any(|e| e.name() == "app:error"));
    assert_eq!(
        (err.message.as_str(), saved.as_str()),
        ("EarnApp returned an error", "EarnApp returned an error"),
        "{events:?}"
    );
    assert!(!format!("{events:?}").contains("Mock"));
}

#[tokio::test]
async fn device_outage_preserves_last_answer() {
    let base = spawn_router(
        Router::new()
            .route(
                "/api/balance",
                post(|| async { Json(json!({"data":{"balance":1}})) }),
            )
            .route(
                "/api/device/status",
                post(|| async { StatusCode::TOO_MANY_REQUESTS }),
            ),
    )
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let state = reg.devices();
    let login = &reader_cases()["proxyrack"].0;
    state.begin_check("proxyrack", "mock-device", login);
    state.end_check("proxyrack", "mock-device", login, false);
    reg.collect("proxyrack", login, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(state.unlinked("proxyrack"), vec!["mock-device"]);
}

#[test]
fn device_replacement_ignores_late_results() {
    let state = cashpilot_desktop_earnings::DeviceState::default();
    let login = BTreeMap::new();
    state.begin_check("earnapp", "one", &login);
    state.end_check("earnapp", "one", &login, false);
    assert_eq!(state.unlinked("earnapp"), ["one"]);
    state.note_device("earnapp", "two");
    assert!(state.unlinked("earnapp").is_empty());
    state.end_check("earnapp", "one", &login, false);
    assert!(state.unlinked("earnapp").is_empty());
}

/// The same device with another login is asked about anew, and the answer to the old login
/// changes nothing, whether it comes before or after the new question.
#[test]
fn a_check_counts_only_for_the_login_it_was_made_with() {
    let state = cashpilot_desktop_earnings::DeviceState::default();
    let login = |name: &str| [("EARNAPP_OAUTH_TOKEN".to_owned(), name.to_owned())].into();
    let (old, new) = (login("old"), login("new"));
    let missing = |login| state.missing("earnapp", "one", login);
    state.begin_check("earnapp", "one", &old);
    state.end_check("earnapp", "one", &old, false);
    assert!(missing(&old) && !missing(&new), "the login was changed");
    state.begin_check("earnapp", "one", &old);
    assert!(missing(&old), "the last answer stays until the next one");
    state.begin_check("earnapp", "one", &new);
    state.end_check("earnapp", "one", &old, false);
    assert!(!missing(&old) && !missing(&new), "a late answer");
    state.end_check("earnapp", "one", &new, false);
    state.end_check("earnapp", "one", &old, true);
    assert!(missing(&new), "a late answer does not end the new one");
    state.note_device("earnapp", "one");
    assert!(missing(&new), "registering the same device asks nothing");
}

/// A deploy registers with all that its container got, which is more than the saved login.
#[test]
fn a_registration_counts_for_the_account_whatever_else_the_container_got() {
    let state = cashpilot_desktop_earnings::DeviceState::default();
    let login = |more: &[(&str, &str)]| -> BTreeMap<String, String> {
        let saved = [("API_KEY", "example"), ("UUID", "peer")];
        let all = saved.iter().chain(more);
        all.map(|(k, v)| (k.to_string(), v.to_string())).collect()
    };
    let (saved, used) = (login(&[]), login(&[("DEVICE_NAME", "here"), ("TZ", "UTC")]));
    let missing = || state.missing("proxyrack", "peer", &saved);

    // The first one, before any check.
    state.note_device("proxyrack", "peer");
    state.end_check("proxyrack", "peer", &used, true);
    assert!(!missing() && state.unlinked("proxyrack").is_empty());

    state.begin_check("proxyrack", "peer", &saved);
    state.end_check("proxyrack", "peer", &saved, false);
    assert!(missing());
    state.note_device("proxyrack", "peer");
    assert!(missing(), "a registration that is under way");
    state.end_check("proxyrack", "peer", &used, true);
    assert!(!missing(), "the device is on the account now");
}

/// `legacy_messages` covers all 20 locales for Earn.fm & Repocket;
/// `latest_earnings` / `get_earnings_summary` hides error rows for non-reader services
/// (with `latest_successful_earning` fallback); `collect_service` refuses non-reader
/// without saving an error row; `Exchange::start_refresh_loop` fetches immediately and
/// stops cleanly on cancel.
#[tokio::test]
async fn legacy_messages_no_reader_filtering_and_exchange_refresh_loop() {
    let en_efm =
        "CASHPILOT_EARNFM_SUPABASE_ANON_KEY must be configured to collect Earn.fm earnings";
    let rewritten_efm = current_message("earnfm", en_efm, "en");
    assert_ne!(rewritten_efm, en_efm);
    let es_rp =
        "Hay que configurar CASHPILOT_REPOCKET_FIREBASE_KEY para recoger las ganancias de Repocket";
    let rewritten_rp = current_message("repocket", es_rp, "en");
    assert_ne!(rewritten_rp, es_rp);
    assert_eq!(
        current_message("earnfm", "ordinary provider timeout", "en"),
        "ordinary provider timeout"
    );
    assert!(has_reader("honeygain"));
    assert!(!has_reader("antgain"));

    // Verify `collect_service` refuses a non-reader slug without writing an error row to `earnings`.
    let dir = TempDir::new().unwrap();
    let reg = Arc::new(LiveCollectorRegistry::default());
    let (app, earnings, _) = make_app_with_registry(dir.path(), reg, &["antgain", "honeygain"]);

    let err = earnings
        .collect_service("antgain")
        .await
        .expect_err("non-reader slug must be refused");
    assert!(
        err.to_string().contains("noReader") || !err.to_string().is_empty(),
        "unexpected error: {err}"
    );
    let err_rows: i64 = app
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM earnings WHERE platform = 'antgain'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(err_rows, 0, "refused non-reader must not save an error row");

    // Seed an older successful row + a newer error row for a non-reader service (`antgain`),
    // and verify `latest_earnings` hides the error row and falls back to the successful row.
    app.with_store_mut(|s| {
        s.write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, account_id, balance, currency, error, created_at) \
                 VALUES ('antgain', 'default', 4.5, 'USD', '', '2026-12-20T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings(platform, account_id, balance, currency, error, created_at) \
                 VALUES ('antgain', 'default', 0.0, 'USD', 'stale error', '2026-12-21T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();
    let latest = earnings.latest_earnings().expect("latest_earnings");
    let ant = latest
        .iter()
        .find(|r| r.platform == "antgain")
        .expect("fallback successful row for antgain");
    assert!(ant.error.is_empty());
    assert!((ant.balance - 4.5).abs() < 1e-6);

    // Verify `Exchange::start_refresh_loop` fetches immediately and stops cleanly on cancel.
    struct CountingSource(Arc<AtomicUsize>);
    impl RateSource for CountingSource {
        fn get(
            &self,
            url: String,
        ) -> cashpilot_desktop_app::BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let body = if url.contains("frankfurter") {
                br#"[{"date":"2024-12-24","base":"USD","quote":"EUR","rate":0.92}]"#.to_vec()
            } else {
                b"{}".to_vec()
            };
            Box::pin(async move { Ok((200, body)) })
        }
    }

    let hits = Arc::new(AtomicUsize::new(0));
    let ex = Arc::new(Exchange::new(
        Arc::new(CountingSource(Arc::clone(&hits))),
        Arc::new(ManualClock::new(1_735_000_000_000)),
    ));
    let cancel = CancellationToken::new();
    let handle = ex.start_refresh_loop(cancel.clone());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "exchange refresh loop must fetch immediately on start"
    );
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("refresh loop must stop cleanly on cancel")
        .expect("join handle ok");
}

#[tokio::test]
async fn cancel_read_and_backoff() {
    for (slug, status) in [
        ("salad", None),
        ("grass", Some(StatusCode::TOO_MANY_REQUESTS)),
        ("vast-ai", Some(StatusCode::SERVICE_UNAVAILABLE)),
    ] {
        let started = Arc::new(tokio::sync::Notify::new());
        let notify = started.clone();
        let base = spawn_router(Router::new().fallback(move || {
            notify.notify_one();
            async move {
                match status {
                    Some(code) => code,
                    None => std::future::pending().await,
                }
            }
        }))
        .await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        let stop = CancellationToken::new();
        let creds = &reader_cases()[slug].0;
        let mut task = reg.collect(slug, creds, stop.clone());
        tokio::select! {_ = started.notified()=>{},_=&mut task=>panic!()}
        let _ = tokio::time::timeout(Duration::from_millis(30), &mut task)
            .await
            .unwrap_err();
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap_err();
    }
}

#[tokio::test]
async fn cancel_login() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reg = LiveCollectorRegistry::new(
        HttpClient::default(),
        all_overrides(&format!("http://{}", listener.local_addr().unwrap())),
    );
    let dir = TempDir::new().unwrap();
    let (app, earnings, _) = make_app_with_registry(dir.path(), Arc::new(reg), &["grass"]);
    let creds = &reader_cases()["grass"].0;
    let task = earnings.test_service_credentials("grass", creds);
    tokio::pin!(task);
    let _socket = tokio::select! {v=listener.accept()=>v.unwrap(),_=&mut task=>panic!()};
    app.cancel();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .outcome,
        "unreachable"
    );
}

#[tokio::test]
async fn desktop_body_limit() {
    let base = spawn_router(Router::new().fallback(|| async {
        format!("{}{}", " ".repeat(8 << 20), json!({"currentBalance":123}))
    }))
    .await;
    let client = HttpClient::default();
    let reg = LiveCollectorRegistry::new(client.clone(), all_overrides(&base));
    assert!(
        reg.collect(
            "salad",
            &reader_cases()["salad"].0,
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert!(
        client
            .get(&base, &[], None, false)
            .await
            .unwrap()
            .body
            .len()
            > 8 << 20
    );
}

#[tokio::test]
async fn login_deadline_includes_idlepay_page() {
    let base = spawn_router(Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(8)).await;
        (
            [("set-cookie", "ipaycsrf=mock")],
            Json(json!({"balance":{"available":0,"estimated":0}})),
        )
    }))
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let cases = reader_cases();
    let check = reg.check_credentials("idlepay", &cases["idlepay"].0);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(17), check)
            .await
            .unwrap()
            .outcome,
        "unreachable"
    );
}

#[tokio::test]
async fn login_outcomes_and_attempts() {
    let mut failures = Vec::new();
    for (slug, code, expected) in [
        ("vast-ai", 200, "unexpected"),
        ("grass", 200, "unexpected"),
        ("bitping", 429, "providerBusy"),
        ("honeygain", 429, "providerBusy"),
        ("grass", 429, "providerBusy"),
        ("bitping", 503, "providerDown"),
        ("honeygain", 503, "providerDown"),
        ("grass", 503, "providerDown"),
        ("traffmonetizer", 503, "providerDown"),
        ("proxyrack", 503, "providerDown"),
        ("vast-ai", 500, "providerDown"),
        ("honeygain", 401, "rejected"),
        ("proxyrack", 200, "ok"),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let base = spawn_router(Router::new().fallback(move |uri: Uri| {
            count.fetch_add(1, Ordering::SeqCst);
            async move {
                if code == 401 && uri.path().ends_with("/tokens") {
                    return (
                        StatusCode::OK,
                        Json(json!({"data":{"access_token":"mock"}})),
                    );
                }
                (
                    StatusCode::from_u16(code).unwrap(),
                    Json(json!({"result":{"data":{}},"data":{"balance":0}})),
                )
            }
        }))
        .await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            reg.check_credentials(slug, &reader_cases()[slug].0),
        )
        .await;
        let n = calls.load(Ordering::SeqCst);
        if !matches!(&result,Ok(r) if r.outcome==expected) || n != if code == 401 { 2 } else { 1 } {
            failures.push(format!("{slug} {code} got {result:?} in {n} requests"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The login check takes every form of the amount the reader takes, and no other.
#[tokio::test]
async fn login_check_and_reader_agree_on_the_amount() {
    let mut failures = Vec::new();
    for (slug, field) in [
        ("bitping", "/usdEarnings"),
        ("grass", "/result/data/totalPoints"),
        ("honeygain", "/data/payout/usd_cents"),
        ("proxyrack", "/data/balance"),
        ("traffmonetizer", "/data/balance"),
    ] {
        for (amount, readable) in [
            (json!(5), true),
            (json!("5.5"), true),
            (json!(" 5.5 "), true),
            (json!("$5.5"), slug == "proxyrack"),
            (json!(" $5.5 "), slug == "proxyrack"),
            (json!("five"), false),
            (json!("NaN"), false),
            (json!(true), false),
            (json!(null), false),
        ] {
            let ReaderCase(mut creds, _, _, requests) = reader_cases().remove(slug).unwrap();
            creds.remove("UUID");
            let mut replies: BTreeMap<String, serde_json::Value> = requests
                .into_iter()
                .map(|(target, _, reply)| (target.split_once(' ').unwrap().1.to_owned(), reply))
                .collect();
            for reply in replies.values_mut() {
                if let Some(value) = reply.pointer_mut(field) {
                    *value = amount.clone();
                }
            }
            let replies = Arc::new(replies);
            let base = spawn_router(Router::new().fallback(move |uri: Uri| {
                let reply = replies.get(uri.path()).cloned().unwrap_or_default();
                async move { Json(reply) }
            }))
            .await;
            let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
            let checked = reg.check_credentials(slug, &creds).await.outcome;
            if checked != if readable { "ok" } else { "unexpected" } {
                failures.push(format!("{slug} {amount}: check says {checked}"));
            }
            if readable {
                let read = reg.collect(slug, &creds, CancellationToken::new()).await;
                if !matches!(&read, Ok(r) if r.balance > 0.0) {
                    failures.push(format!("{slug} {amount}: read says {read:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test]
async fn repeat_safe_reads_only() {
    for (slug, n) in [
        ("salad", 3),
        ("proxyrack", 3),
        ("grass", 3),
        ("vast-ai", 3),
        ("iproyal", 1),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let base=spawn_router(Router::new().fallback(move ||{
            let i=count.fetch_add(1,Ordering::SeqCst);
            async move {
                let status=match i{0=>StatusCode::SERVICE_UNAVAILABLE,1=>StatusCode::TOO_MANY_REQUESTS,_=>StatusCode::OK};
                (status,[("retry-after","0")],Json(json!({"currentBalance":5,"data":{"balance":5},"result":{"data":{"totalPoints":5}},"total":5})))
            }
        })).await;
        let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
        let mut creds = reader_cases()[slug].0.clone();
        creds.remove("UUID");
        let res = reg.collect(slug, &creds, CancellationToken::new()).await;
        assert_eq!(calls.load(Ordering::SeqCst), n, "{slug}");
        if n == 3 {
            assert_eq!(res.unwrap().balance, 5.0);
        }
    }
}

#[tokio::test]
async fn retry_transport_disconnects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reg = LiveCollectorRegistry::new(
        HttpClient::default(),
        all_overrides(&format!("http://{}", listener.local_addr().unwrap())),
    );
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            drop(listener.accept().await.unwrap());
        }
    });
    let start = tokio::time::Instant::now();
    reg.collect(
        "salad",
        &reader_cases()["salad"].0,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(start.elapsed() >= Duration::from_millis(1500));
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn amount_edge_cases() {
    let base = spawn_router(Router::new().fallback(|uri: Uri| async move {
        Json(match uri.path() {
            "/dashboard/api/money" => json!({"error":"","balance":5}),
            "/retrieveUser" => json!({"result":{"data":{"totalPoints":0}}}),
            "/activeDevices" => {
                json!({"result":{"data":[{"aggUptime":3600,"ipScore":100,"multiplier":0}]}})
            }
            _ => json!({"balance":{"available":1e308,"estimated":1e308}}),
        })
    }))
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let mut failures = vec![];
    for (slug, expected) in [("grass", Some(50.0)), ("earnapp", Some(5.0))] {
        let got = reg
            .collect(slug, &reader_cases()[slug].0, CancellationToken::new())
            .await
            .ok()
            .map(|r| r.balance);
        if got != expected {
            failures.push((slug, got));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn reject_overflow() {
    let base =
        spawn_router(Router::new().fallback(|| async { Json(json!({"estimatedPayout":1e308})) }))
            .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    assert!(
        reg.collect("storj", &Fields::new(), CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn bytelixir_account_history() {
    let base =
        spawn_router(Router::new().fallback(|| async { Json(json!({"data":{"balance":0}})) }))
            .await;
    let dir = TempDir::new().unwrap();
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let (app, earnings, _) = make_app_with_registry(dir.path(), Arc::new(reg), &["bytelixir"]);
    for (session, allowed) in [("mock-one", true), ("mock-two", true), ("mock-one", false)] {
        app.save_credentials(
            "bytelixir",
            &Fields::from([("BYTELIXIR_SESSION".into(), session.into())]),
        )
        .unwrap();
        let rec = earnings.collect_service("bytelixir").await.unwrap();
        if !allowed {
            app.with_store(|s| {
                s.connection()
                    .execute(
                        "UPDATE earnings SET balance='corrupt' WHERE platform='bytelixir'",
                        [],
                    )
                    .unwrap()
            })
            .unwrap();
            assert!(
                earnings.collect_service("bytelixir").await.is_err(),
                "failed database read"
            );
        }
        assert_eq!(rec.error.is_empty(), allowed);
    }
}

async fn bytelixir_two_days(
    first_page: &'static str,
    second_page: &'static str,
) -> (String, f64, f64) {
    let first = Arc::new(AtomicBool::new(true));
    let base = spawn_router(
        Router::new()
            .route(
                "/",
                get(move || {
                    let page = if first.swap(false, Ordering::SeqCst) {
                        first_page
                    } else {
                        second_page
                    };
                    async move { format!("<span>$</span>{page}<span></span>") }
                }),
            )
            .route(
                "/api/v1/user",
                get(|| async { Json(json!({"data":{"balance":"1.25"}})) }),
            ),
    )
    .await;
    let dir = TempDir::new().unwrap();
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let (app, earnings, _) = make_app_with_registry(dir.path(), Arc::new(reg), &["bytelixir"]);
    app.save_credentials("bytelixir", &reader_cases()["bytelixir"].0)
        .unwrap();
    let day_one = earnings.collect_service("bytelixir").await.unwrap();
    app.with_store(|store| {
        store
            .connection()
            .execute(
                "UPDATE earnings SET created_at=strftime('%Y-%m-%dT%H:%M:%SZ',created_at,'-1 day')",
                [],
            )
            .unwrap()
    })
    .unwrap();
    let day_two = earnings.collect_service("bytelixir").await.unwrap();
    assert!(day_two.error.is_empty(), "{}", day_two.error);
    let summary = earnings.get_earnings_summary().unwrap();
    (day_one.error, day_two.balance, summary.today)
}

#[tokio::test]
async fn bytelixir_dashboard_zero_after_withdrawal() {
    let (error, balance, _) = bytelixir_two_days("6.50", "0.00").await;
    assert!(error.is_empty());
    assert_eq!(balance, 0.0);
}

#[tokio::test]
async fn bytelixir_dashboard_zero_twice() {
    let (error, balance, _) = bytelixir_two_days("0.00", "0.00").await;
    assert!(error.is_empty());
    assert_eq!(balance, 0.0);
}

#[tokio::test]
async fn bytelixir_withdrawable_amount_is_no_baseline() {
    let (error, balance, today) = bytelixir_two_days("", "6.50").await;
    assert_eq!((balance, today), (6.50, 0.0));
    assert!(!error.is_empty());
}

#[test]
fn short_values_preserve_error_text() {
    let creds = Fields::from([("count".into(), "0".into()), ("region".into(), "éé".into())]);
    assert_eq!(scrub_credentials("HTTP 503 éé", &creds), "HTTP 503 éé");
}

#[tokio::test]
async fn earnapp_http_status_without_echo() {
    let base = spawn_router(
        Router::new()
            .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({"error":"mock-echo"}))) }),
    )
    .await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let err = reg
        .collect(
            "earnapp",
            &reader_cases()["earnapp"].0,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.message, "EarnApp returned an error (HTTP 404)");
}

#[tokio::test]
async fn cancelled_record_leaves_no_error() {
    let dir = TempDir::new().unwrap();
    let base = spawn_router(Router::new()).await;
    let reg = LiveCollectorRegistry::new(HttpClient::default(), all_overrides(&base));
    let (app, earnings, sink) = make_app_with_registry(dir.path(), Arc::new(reg), &["salad"]);
    app.save_credentials("salad", &reader_cases()["salad"].0)
        .unwrap();
    app.cancel();
    let result = earnings.collect_service("salad").await;
    assert!(earnings.latest_earnings().unwrap().is_empty(), "{result:?}");
    assert!(
        !sink
            .events()
            .iter()
            .any(|event| event.name() == "app:error")
    );
}
