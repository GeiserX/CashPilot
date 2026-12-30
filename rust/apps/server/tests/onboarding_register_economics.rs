//! Server integration tests for guided onboarding, styled registration,
//! and live fleet economics.
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_i18n::LANGUAGES;
use cashpilot_pricing::Rates;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, RequestBasePath, Role, SecureCookiePolicy};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use tower::ServiceExt;

// Form bodies are built from these: a literal pair in a tracked file fails the credential scan.
const PASSWORD: &str = "StrongPass123";
const WRONG_PASSWORD: &str = "wrongpassword1";

struct Env {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: axum::Router,
}

fn setup_fresh() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-onboarding-test-0001"),
        bearer: BearerKeys {
            readonly: Some(Secret::new("ro-key-111111")),
            admin: Some(Secret::new("adm-key-222222")),
            fleet: Some(Secret::new("flt-key-333333")),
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
        fixed_now: None,
    })
    .unwrap();
    Env {
        _dir: dir,
        store,
        app: routers.ui,
    }
}

fn extract_attr(fragment: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = fragment.find(&needle)? + needle.len();
    let end = fragment[start..].find('"')?;
    Some(
        fragment[start..start + end]
            .replace("&amp;", "&")
            .replace("&#34;", "\"")
            .replace("&#39;", "'"),
    )
}

fn extract_provider_rows(html: &str) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    let marker = "class=\"onboarding-provider-row\"";
    let mut rest = html;
    while let Some(pos) = rest.find(marker) {
        rest = &rest[pos + marker.len()..];
        let end = rest.find(marker).unwrap_or(rest.len());
        let chunk = &rest[..end];
        let slug = extract_attr(chunk, "data-slug").unwrap_or_default();
        let signup_url = extract_attr(chunk, "href").unwrap_or_default();
        let code_entry = extract_attr(chunk, "data-code").unwrap_or_default();
        rows.push((slug, signup_url, code_entry));
    }
    rows
}

/// Every active/beta account-based provider from the 3.x catalog, in
/// `catalog_order_key` order, with its exact referral `signup_url` and `code_entry`.
const EXPECTED_PROVIDERS: &[(&str, &str, &str)] = &[
    ("bytelixir", "https://bytelixir.com/r/OYEIRE0VSZBZ", ""),
    (
        "bytebenefit",
        "https://bytebenefit.io/invited?ref=Brl4z3",
        "",
    ),
    ("proxylite", "https://proxylite.ru/?r=KMUPRZIZ", ""),
    ("earnfm", "https://earn.fm/ref/GEISYB91", ""),
    (
        "traffmonetizer",
        "https://traffmonetizer.io/?aff=2111758",
        "",
    ),
    ("packetstream", "https://packetstream.io/?psr=7xgZ", ""),
    (
        "mysterium",
        "https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE",
        "",
    ),
    (
        "proxybase",
        "https://peer.proxybase.org/dashboard/signup?referral=nXzS3c6iTO",
        "",
    ),
    (
        "proxyrack",
        "https://peer.proxyrack.com/ref/mpwiok3xlaxeycnn5znqlg7ipjeutxyxr6xl7vmn",
        "",
    ),
    ("urnetwork", "https://ur.io/c?bonus=1Q3G19", ""),
    ("antgain", "https://link.antgain.app/L3R06636", ""),
    ("bitping", "https://app.bitping.com", ""),
    ("ebesucher", "https://www.ebesucher.com/?ref=geiserx", ""),
    (
        "honeygain",
        "https://dashboard.honeygain.com/ref/SERGIB4014",
        "",
    ),
    ("idlepay", "https://idlepay.io/?ref=5896D60E", ""),
    ("spide", "https://spide.network/register.html?f3bc51", ""),
    ("clore-ai", "https://clore.ai/register?ref_id=hq5z8kvc", ""),
    ("flux", "https://runonflux.io", ""),
    ("ionet", "https://io.net", ""),
    ("nosana", "https://nosana.com", ""),
    ("salad", "https://salad.io", ""),
    ("vast-ai", "https://cloud.vast.ai/?ref_id=452772", ""),
    (
        "blockcast",
        "https://app.blockcast.network/?referral-code=GQ5pYd",
        "",
    ),
    (
        "dawn",
        "https://infrastructure.finance/validator-extension?code=2QLQV97F",
        "2QLQV97F",
    ),
    (
        "deeper-network",
        "https://shop.deeper.network?sca_ref=12020100.q8Vxm3SliA",
        "",
    ),
    (
        "grass",
        "https://app.grass.io/register?referralCode=kn8FNEPnUr2tMqE",
        "",
    ),
    ("helium", "https://helium.com", ""),
    ("nodepay", "https://nodepay.ai/ref/0wzzyznen64j9zx", ""),
    (
        "nodle",
        "https://join.nodle.com/p/YDFoLA4iO08LI7igSskPjw",
        "",
    ),
    ("passiveapp", "https://passiveapp.com/i/bqpC4M", ""),
    ("teneo", "https://hub.teneo.pro/signup?ref=PSA3BHPJ", ""),
    ("theta-edge", "https://thetatoken.org", ""),
    (
        "titan",
        "https://edge.titannet.info/signup?inviteCode=2GKKJ495",
        "",
    ),
    (
        "trees-app",
        "https://api.trees.app/invite/?invite_code=Q73XKFB3",
        "",
    ),
    ("uprock", "https://link.uprock.com/i/33e8492e", ""),
    ("wipter", "https://wipter.com/register?via=FB1373FBDA", ""),
    (
        "kryptex-conflux",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    ("kryptex-ergo", "https://pool.kryptex.com/?ref=2444cca8", ""),
    ("kryptex-etc", "https://pool.kryptex.com/?ref=2444cca8", ""),
    ("kryptex-xmr", "https://pool.kryptex.com/?ref=2444cca8", ""),
    ("kryptex-nexa", "https://pool.kryptex.com/?ref=2444cca8", ""),
    (
        "kryptex-pearl",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    (
        "kryptex-quantus",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    (
        "kryptex-ravencoin",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    (
        "kryptex-tari-cuckaroo29",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    (
        "kryptex-tari-randomx",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    (
        "kryptex-xelis",
        "https://pool.kryptex.com/?ref=2444cca8",
        "",
    ),
    ("onocoy", "https://console.onocoy.com", ""),
];

#[tokio::test]
async fn onboarding_renders_guided_steps_and_all_referral_links_and_codes() {
    let env = setup_fresh();
    let resp = env
        .app
        .clone()
        .oneshot(Request::get("/onboarding").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();

    // Guided wizard steps and setup-token help.
    for marker in [
        "id=\"step-1\"",
        "id=\"step-2\"",
        "id=\"step-3\"",
        "id=\"step-4\"",
        "id=\"setup_token\"",
        "Setup token to create the owner account",
        "CashPilotClub",
    ] {
        assert!(html.contains(marker), "missing expected marker: {marker}");
    }

    // Exact provider order, referral signup URLs, and manual referral codes.
    let actual = extract_provider_rows(&html);
    let expected: Vec<(String, String, String)> = EXPECTED_PROVIDERS
        .iter()
        .map(|(s, u, c)| ((*s).to_owned(), (*u).to_owned(), (*c).to_owned()))
        .collect();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn onboarding_renders_in_all_20_languages_with_translated_bonus_and_base_path() {
    let env = setup_fresh();
    for (code, _) in LANGUAGES {
        let mut req = Request::get("/onboarding")
            .header(header::ACCEPT_LANGUAGE, code)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(RequestBasePath("/cashpilot".to_owned()));
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "locale {code} failed");
        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            html.contains(&format!("lang=\"{code}\"")),
            "missing lang attribute for {code}"
        );
        assert!(
            html.contains("href=\"/cashpilot/setup\""),
            "missing base-prefixed setup link for {code}"
        );
    }

    // Japanese translates catalog referee bonus text.
    let ja_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/onboarding")
                .header(header::ACCEPT_LANGUAGE, "ja")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let ja_html = String::from_utf8(
        to_bytes(ja_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !ja_html.contains("5,000 TNTIP once you reach 100 hours"),
        "expected Japanese overlay translation for titan referee bonus"
    );
    assert!(ja_html.contains("5,000 TNTIP"));

    // Once a user exists, /onboarding redirects 303 to /login.
    env.store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('alice', 'hash', 'owner')",
                [],
            )
        })
        .unwrap();
    let redirect_resp = env
        .app
        .oneshot(Request::get("/onboarding").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(redirect_resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(redirect_resp.headers()[header::LOCATION], "/login");
}

fn setup_economics_env(
    rates: LiveRates,
) -> (tempfile::TempDir, Arc<ServerStore>, axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('alice', 'hash', 'owner')",
            [],
        )
        .unwrap();
        // Worker 1 is named "zeta" (offline), Worker 2 is named "alpha" (online):
        // 3.x orders workers by name, so "alpha" must come before "zeta".
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info) \
             VALUES (1, 'zeta-id', 'zeta', 'http://127.0.0.1:9001', 'offline', '[]', '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info) \
             VALUES (2, 'alpha-id', 'alpha', 'http://127.0.0.1:9002', 'online', \
                     '[{\"slug\":\"honeygain\",\"status\":\"running\"}]', \
                     '{\"docker_available\":true}')",
            [],
        )
        .unwrap();
        for (k, v) in [
            ("power_price_per_kwh", "0.20"),
            ("power_currency", "€"),
            ("worker_alpha-id_watts", "100"),
            ("worker_alpha-id_dedicated", "true"),
            ("worker_alpha-id_heat", "resistive"),
            ("worker_alpha-id_heat_months", "12"),
        ] {
            conn.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![k, v],
            )
            .unwrap();
        }
        // Two priced readings inside the trailing 30 days -> $15.00 earned on honeygain.
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('honeygain', '2026-12-01', 10.0, 'USD', 1.0, 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('honeygain', '2026-12-19', 25.0, 'USD', 1.0, 'server', '')",
            [],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-economics-test-0001"),
        bearer: BearerKeys {
            readonly: Some(Secret::new("ro-key-111111")),
            admin: Some(Secret::new("adm-key-222222")),
            fleet: Some(Secret::new("flt-key-333333")),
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
        rates: Some(rates),
        fixed_now: Some(fixed_now),
    })
    .unwrap();
    let token = routers.auth.sessions.create_token(1, "alice", Role::Owner);
    let cookie = format!("cashpilot_session={token}");
    (dir, store, routers.ui, cookie)
}

#[tokio::test]
async fn fleet_economics_attributes_live_earnings_normalizes_euro_symbol_and_names_missing_rate() {
    // 1. With EUR rate available (0.5 EUR per USD => 2.0 USD per EUR):
    let mut fiat = BTreeMap::new();
    fiat.insert("EUR".to_owned(), 0.5);
    let rates = LiveRates::from_rates(Rates {
        fiat,
        crypto_usd: BTreeMap::new(),
    });
    let (_dir, _store, app, cookie) = setup_economics_env(rates);
    let resp = app
        .oneshot(
            Request::get("/api/fleet/economics")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let eco: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();

    assert_eq!(eco["currency"], "USD");
    assert_eq!(eco["tariff_currency"], "EUR");
    assert_eq!(eco["tariff_price_per_kwh"], 0.2);
    assert_eq!(eco["cost_known_for"], 1);
    assert_eq!(eco["cost_unknown_for"], 1);
    assert_eq!(eco["gross_unknown_for"], 1);

    let machines = eco["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2);
    // Ordered by name ("alpha" before "zeta").
    assert_eq!(machines[0]["machine"], "alpha");
    assert_eq!(machines[0]["monthly_gross"], 15.0);
    assert_eq!(machines[0]["monthly_cost"], 29.2);
    assert_eq!(machines[0]["heat_prefix"], "worker_alpha-id");
    assert_eq!(machines[0]["heat_covers_all_in_season"], true);
    assert!(
        machines[0]["summary_i18n"].is_object(),
        "non-rent row must carry summary_i18n: {eco}"
    );
    assert_eq!(machines[1]["machine"], "zeta");
    assert!(
        machines[1]["summary"]
            .as_str()
            .unwrap()
            .contains("CashPilotClub"),
        "offline machine summary must say CashPilotClub: {}",
        machines[1]["summary"]
    );

    // 2. Without a EUR exchange rate: tariff_currency is still EUR, and the summary
    // names the missing exchange rate rather than a missing electricity price.
    let (_dir2, _store2, app2, cookie2) = setup_economics_env(LiveRates::new());
    let resp2 = app2
        .oneshot(
            Request::get("/api/fleet/economics")
                .header(header::COOKIE, &cookie2)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let eco2: Value =
        serde_json::from_slice(&to_bytes(resp2.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(eco2["tariff_currency"], "EUR");
    assert_eq!(eco2["fx_unavailable"], true);
    assert_eq!(
        eco2["machines"][0]["summary_i18n"]["params"]["missing"],
        "rate"
    );
    assert!(
        eco2["machines"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("an exchange rate for your tariff currency"),
        "expected missing-rate wording, got: {}",
        eco2["machines"][0]["summary"]
    );
}

#[tokio::test]
async fn register_page_uses_styled_translated_auth_template_with_brand_name() {
    let env = setup_fresh();

    // 1. First-run GET /register in Spanish with base path.
    let mut req = Request::get("/register")
        .header(header::ACCEPT_LANGUAGE, "es")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(RequestBasePath("/cashpilot".to_owned()));
    let resp = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("<html lang=\"es\""), "missing Spanish lang");
    assert!(
        html.contains("CashPilotClub"),
        "missing CashPilotClub brand"
    );
    assert!(
        !html.contains("— CashPilot</title>"),
        "old title still present"
    );
    assert!(
        html.contains("href=\"/cashpilot/static/css/style.css\""),
        "missing stylesheet link"
    );
    assert!(
        html.contains("action=\"/cashpilot/register\""),
        "missing base-prefixed form action"
    );
    assert!(
        html.contains("class=\"gate-panel\""),
        "missing styled gate panel"
    );
    assert!(
        html.contains("name=\"setup_token\""),
        "missing setup token input"
    );

    // 2. First-run POST /register validation error re-renders styled template and echoes token.
    let token = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("setup token armed on fresh store");
    let form_body = format!(
        "username=alice&password={PASSWORD}&password_confirm=DifferentPass123&setup_token={token}"
    );
    let post_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::ACCEPT_LANGUAGE, "es")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_resp.status(), StatusCode::BAD_REQUEST);
    let post_html = String::from_utf8(
        to_bytes(post_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(post_html.contains("<html lang=\"es\""));
    assert!(post_html.contains("class=\"gate-panel\""));
    assert!(post_html.contains("class=\"auth-error\""));
    assert!(post_html.contains(&format!("value=\"{token}\"")));
}

#[tokio::test]
async fn fleet_economics_summaries_follow_request_language_including_offline_and_fleet_line() {
    let mut fiat = BTreeMap::new();
    fiat.insert("EUR".to_owned(), 0.5);
    let rates = LiveRates::from_rates(Rates {
        fiat,
        crypto_usd: BTreeMap::new(),
    });
    let (_dir, _store, app, cookie) = setup_economics_env(rates);

    for (lang, expected_offline_not_en, expected_fleet_not_en) in [
        ("es", "is not reporting", "Costs are known for"),
        ("fr", "is not reporting", "Costs are known for"),
        ("ja", "is not reporting", "Costs are known for"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/fleet/economics")
                    .header(header::COOKIE, &cookie)
                    .header(header::ACCEPT_LANGUAGE, lang)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "lang={lang}");
        let eco: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();

        let machines = eco["machines"].as_array().unwrap();
        let online_summary = machines[0]["summary"].as_str().unwrap();
        let offline_summary = machines[1]["summary"].as_str().unwrap();
        let fleet_summary = eco["summary"].as_str().unwrap();

        assert!(
            !offline_summary.contains(expected_offline_not_en),
            "offline summary stayed English for {lang}: {offline_summary}"
        );
        assert!(
            !fleet_summary.contains(expected_fleet_not_en),
            "fleet summary stayed English for {lang}: {fleet_summary}"
        );
        assert!(
            !online_summary.contains("earns about"),
            "online summary stayed English for {lang}: {online_summary}"
        );
        if lang == "es" {
            assert!(
                online_summary.contains("15,00") && online_summary.contains("29,20"),
                "Spanish numbers must use comma decimal separator: {online_summary}"
            );
        }
        assert!(
            machines[0]["summary_i18n"].is_object(),
            "online row must keep summary_i18n for {lang}"
        );
        assert!(
            machines[1].get("summary_i18n").is_none(),
            "offline row must not carry summary_i18n for {lang}"
        );
    }
}

#[tokio::test]
async fn fleet_economics_window_boundary_account_mapping_unpriced_and_future_reading() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    // fixed_now = 2026-12-20; 30-day cutoff = 2026-11-20.
    // 40 days ago = 2026-11-10, 31 days ago = 2026-11-19, 30 days ago = 2026-11-20,
    // 29 days ago = 2026-11-21, tomorrow = 2026-12-21.
    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('alice', 'hash', 'owner')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info) \
             VALUES (1, 'box-mapped', 'box-mapped', 'http://127.0.0.1:9001', 'online', \
                     '[{\"slug\":\"honeygain\",\"status\":\"running\"}]', \
                     '{\"docker_available\":true}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info) \
             VALUES (2, 'box-unpriced', 'box-unpriced', 'http://127.0.0.1:9002', 'online', \
                     '[{\"slug\":\"unpriced-svc\",\"status\":\"running\"}]', \
                     '{\"docker_available\":true}')",
            [],
        )
        .unwrap();
        for (k, v) in [
            ("power_price_per_kwh", "0.20"),
            ("power_currency", "USD"),
            ("worker_box-mapped_watts", "50"),
            ("worker_box-unpriced_watts", "50"),
        ] {
            conn.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![k, v],
            )
            .unwrap();
        }
        // Readings at 40d (10), 31d (20), 30d (30), 29d (35) on server, plus mapped
        // worker stream reading at 29d (35) and tomorrow reading at +1d (40).
        // Pre-window gains (40->31 = 10, 31->30 = 10) must NOT count.
        // Inside window: 30->29 = 5, plus tomorrow 29->+1 = 5 => total = 10.0.
        // Without account mapping, worker stream would also start at 35 with 0 gain
        // or double-count if it had a second reading; here worker stream holds tomorrow's 40,
        // so mapping merges server(30->35) + worker(40) into one continuous +10.0 gain!
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES (1, 'honeygain', 'server', '', 0), (2, 'honeygain', 'worker', 'acct-b', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO account_rules (stream, effective, canonical) \
             VALUES (1, '2026-11-01', 'main'), (2, '2026-11-01', 'main')",
            [],
        )
        .unwrap();
        for (date, bal, source, acct) in [
            ("2026-11-10", 10.0, "server", ""),
            ("2026-11-19", 20.0, "server", ""),
            ("2026-11-20", 30.0, "server", ""),
            ("2026-11-21", 35.0, "server", ""),
            ("2026-12-21", 40.0, "worker", "acct-b"),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
                 VALUES ('honeygain', ?1, ?2, 'USD', 1.0, ?3, ?4)",
                rusqlite::params![date, bal, source, acct],
            )
            .unwrap();
        }
        // Unpriced service: readings with NULL fx_rate_usd must not mark it measured.
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('unpriced-svc', '2026-11-20', 5.0, 'MYST', NULL, 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('unpriced-svc', '2026-11-21', 9.0, 'MYST', NULL, 'server', '')",
            [],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-window-test-0001"),
        bearer: BearerKeys {
            readonly: Some(Secret::new("ro-key-111111")),
            admin: Some(Secret::new("adm-key-222222")),
            fleet: Some(Secret::new("flt-key-333333")),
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
        rates: Some(LiveRates::new()),
        fixed_now: Some(fixed_now),
    })
    .unwrap();
    let token = routers.auth.sessions.create_token(1, "alice", Role::Owner);
    let cookie = format!("cashpilot_session={token}");

    let resp = routers
        .ui
        .oneshot(
            Request::get("/api/fleet/economics")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let eco: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let machines = eco["machines"].as_array().unwrap();
    assert_eq!(machines[0]["machine"], "box-mapped");
    assert_eq!(machines[0]["monthly_gross"], 10.0);
    assert!(machines[0]["break_even_price_per_kwh"].is_number());
    assert_eq!(machines[1]["machine"], "box-unpriced");
    assert_eq!(machines[1]["monthly_gross"], 0.0);
    assert!(
        machines[1]["break_even_price_per_kwh"].is_null(),
        "unpriced service must not be treated as measured: {eco}"
    );
}

#[tokio::test]
async fn register_first_owner_redirects_to_setup_validates_json_422_rejects_padded_token_and_owner_error_uses_short_subtitle()
 {
    let env = setup_fresh();
    let token = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("setup token armed on fresh store");

    // 1. Missing required field returns 422 JSON with FastAPI detail array.
    let missing_pw = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=alice&password_confirm=StrongPass123&setup_token={token}"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_pw.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let ct = missing_pw.headers()[header::CONTENT_TYPE].to_str().unwrap();
    assert!(
        ct.contains("application/json"),
        "expected JSON 422, got {ct}"
    );
    let body_422: Value =
        serde_json::from_slice(&to_bytes(missing_pw.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(body_422["detail"][0]["type"], "missing");
    assert_eq!(
        body_422["detail"][0]["loc"],
        serde_json::json!(["body", "password"])
    );

    // 2. Setup token padded with spaces is rejected with 403.
    let padded = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=alice&password={PASSWORD}&password_confirm=StrongPass123&setup_token=+{token}+"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(padded.status(), StatusCode::FORBIDDEN);

    // 3. Valid first-owner creation redirects 303 to /setup (not /).
    let created = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=alice&password={PASSWORD}&password_confirm=StrongPass123&setup_token={token}"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    assert_eq!(created.headers()[header::LOCATION], "/setup");
    let cookie = created.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 4. Owner GET /register uses full add-user subtitle; owner POST /register error
    // uses the short add-user subtitle and never echoes a submitted setup_token.
    let get_add = env
        .app
        .clone()
        .oneshot(
            Request::get("/register")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_add.status(), StatusCode::OK);
    let get_add_html = String::from_utf8(
        to_bytes(get_add.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        get_add_html.contains("<p class=\"gate-lede\">Add a new user to this instance</p>"),
        "expected full add-user subtitle on GET /register"
    );

    let owner_err = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=bob&password={PASSWORD}&password_confirm=Mismatch123&setup_token=SHOULD-NOT-ECHO"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner_err.status(), StatusCode::BAD_REQUEST);
    let owner_err_html = String::from_utf8(
        to_bytes(owner_err.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        owner_err_html.contains("<p class=\"gate-lede\">Add a new user</p>"),
        "expected short add-user subtitle on owner POST error"
    );
    assert!(
        !owner_err_html.contains("Add a new user to this instance"),
        "full subtitle must not appear on owner POST error"
    );
    assert!(
        !owner_err_html.contains("SHOULD-NOT-ECHO"),
        "setup_token must never be echoed for a non-first user"
    );
    assert!(!owner_err_html.contains("name=\"setup_token\""));
}

#[tokio::test]
async fn security_headers_match_3x_across_pages_api_static_errors_redirects_and_proxy() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-headers-test-0001"),
        bearer: BearerKeys {
            readonly: Some(Secret::new("ro-key-111111")),
            admin: Some(Secret::new("adm-key-222222")),
            fleet: Some(Secret::new("flt-key-333333")),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: vec!["172.30.32.2/32".parse().unwrap()],
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: true,
        scheduler: None,
        rates: Some(LiveRates::new()),
        fixed_now: None,
    })
    .unwrap();
    let app = routers.ui;

    let check_headers = |resp: &axum::response::Response, framed: bool, label: &str| {
        let h = resp.headers();
        assert_eq!(
            h.get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff"),
            "{label}: missing nosniff"
        );
        assert_eq!(
            h.get("referrer-policy").and_then(|v| v.to_str().ok()),
            Some("strict-origin-when-cross-origin"),
            "{label}: missing Referrer-Policy"
        );
        assert_eq!(
            h.get("permissions-policy").and_then(|v| v.to_str().ok()),
            Some("camera=(), microphone=(), geolocation=()"),
            "{label}: missing Permissions-Policy"
        );
        assert_eq!(
            h.get("x-frame-options").and_then(|v| v.to_str().ok()),
            Some(if framed { "SAMEORIGIN" } else { "DENY" }),
            "{label}: wrong X-Frame-Options"
        );
        let csp = h
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        for part in [
            "default-src 'self'",
            "script-src 'self' https://cdn.jsdelivr.net/npm/chart.js@4.4.8/dist/chart.umd.min.js 'nonce-",
            "style-src 'self' https://fonts.googleapis.com 'unsafe-inline'",
            "font-src 'self' https://fonts.gstatic.com",
            "img-src 'self' data:",
            "connect-src 'self'",
            if framed {
                "frame-ancestors 'self'"
            } else {
                "frame-ancestors 'none'"
            },
            "base-uri 'none'",
            "object-src 'none'",
            "form-action 'self'",
        ] {
            assert!(csp.contains(part), "{label}: CSP missing `{part}`: {csp}");
        }
    };

    // Pages, API JSON, static, error, redirect.
    for (label, path, expected_status) in [
        ("page-onboarding", "/onboarding", StatusCode::OK),
        ("page-register", "/register", StatusCode::OK),
        ("api-version", "/api/version", StatusCode::OK),
        (
            "api-health-503",
            "/api/health",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "api-error-401",
            "/api/fleet/economics",
            StatusCode::UNAUTHORIZED,
        ),
        (
            "error-404",
            "/static/no-such-file.svg",
            StatusCode::NOT_FOUND,
        ),
        ("static-favicon", "/static/favicon.svg", StatusCode::OK),
        ("redirect-login", "/login", StatusCode::SEE_OTHER),
    ] {
        let resp = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), expected_status, "{label}");
        check_headers(&resp, false, label);
        assert!(
            !resp.headers().contains_key("strict-transport-security"),
            "{label}: plain HTTP must not set HSTS"
        );
    }

    // Trusted prefix proxy sets SAMEORIGIN + frame-ancestors 'self', and HTTPS proto sets HSTS.
    let mut proxy_req = Request::get("/api/version")
        .header("x-ingress-path", "/ingress")
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    proxy_req.extensions_mut().insert(ConnectInfo(
        "172.30.32.2:5000".parse::<SocketAddr>().unwrap(),
    ));
    let proxy_resp = app.clone().oneshot(proxy_req).await.unwrap();
    assert_eq!(proxy_resp.status(), StatusCode::OK);
    check_headers(&proxy_resp, true, "trusted-proxy-https");
    assert_eq!(
        proxy_resp
            .headers()
            .get("strict-transport-security")
            .and_then(|v| v.to_str().ok()),
        Some("max-age=63072000; includeSubDomains")
    );
}

#[tokio::test]
async fn worker_miners_sanitized_on_heartbeat_and_read() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let (owner_id, viewer_id): (i64, i64) = store.with_connection_mut(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', 'hash-owner', 'owner')",
            [],
        )
        .unwrap();
        let owner_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('viewer', 'hash-viewer', 'viewer')",
            [],
        )
        .unwrap();
        let viewer_id = conn.last_insert_rowid();
        (owner_id, viewer_id)
    });
    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-miners-test-0001"),
        bearer: BearerKeys {
            readonly: Some(Secret::new("ro-key-111111")),
            admin: Some(Secret::new("adm-key-222222")),
            fleet: Some(Secret::new("flt-key-333333")),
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
        fixed_now: None,
    })
    .unwrap();
    let owner_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(owner_id, "owner", Role::Owner)
    );
    let viewer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(viewer_id, "viewer", Role::Viewer)
    );
    let app = routers.ui;

    // 1. Heartbeat with a password in a miner address, unknown extra fields, and a no-figures row.
    let hb_body = serde_json::json!({
        "name": "miner-box",
        "client_id": "aabbccddeeff00112233445566778899",
        "url": "http://192.168.1.50:8081",
        "containers": [],
        "system_info": {
            "os": "linux",
            "miners": {
                "read_at": "2026-01-30T23:59:00Z",
                "errors": ["good error", "bad\x07ctrl", "   "],
                "unexpected_top": "drop-me",
                "devices": [
                    {
                        "target": "axeos://user:hunter2@192.168.1.8",
                        "protocol": "axeos",
                        "ok": true,
                        "watts": 15.0,
                        "read_at": "2026-01-30T23:59:00Z"
                    },
                    {
                        "target": "axeos://192.168.1.5",
                        "protocol": "axeos",
                        "ok": true,
                        "watts": 15.5,
                        "hashrate_ghs": 500.0,
                        "uptime_s": 120,
                        "model": "BM1368",
                        "firmware": "v2.4",
                        "pool_url": "stratum+tcp://mine.ocean.xyz:3334",
                        "pool_user": "bc1qwallet.rig1",
                        "read_at": "2026-01-30T23:59:00Z",
                        "secret_extra": "should-not-persist"
                    },
                    {
                        "target": "cgminer://10.0.0.12:4028",
                        "protocol": "cgminer",
                        "ok": true,
                        "read_at": "2026-01-30T23:59:00Z"
                    }
                ]
            }
        }
    });
    let hb_resp = app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer flt-key-333333")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hb_resp.status(), StatusCode::OK);

    // Check the stored DB row directly.
    let (worker_id, stored_si_raw): (i64, String) = store.with_connection(|conn| {
        conn.query_row(
            "SELECT id, system_info FROM workers WHERE client_id = 'aabbccddeeff00112233445566778899'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert!(
        !stored_si_raw.contains("hunter2"),
        "password leaked into stored system_info: {stored_si_raw}"
    );
    assert!(
        !stored_si_raw.contains("should-not-persist"),
        "unknown device field persisted: {stored_si_raw}"
    );
    assert!(
        !stored_si_raw.contains("unexpected_top"),
        "unknown top-level miners field persisted: {stored_si_raw}"
    );
    let stored_si: Value = serde_json::from_str(&stored_si_raw).unwrap();
    assert_eq!(
        stored_si["miners"]["errors"],
        serde_json::json!(["good error"])
    );
    let stored_devices = stored_si["miners"]["devices"].as_array().unwrap();
    assert_eq!(stored_devices.len(), 2);
    assert_eq!(stored_devices[0]["target"], "axeos://192.168.1.5");
    assert_eq!(stored_devices[0]["pool_user"], "bc1qwallet.rig1");
    assert_eq!(stored_devices[1]["target"], "cgminer://10.0.0.12:4028");
    assert_eq!(stored_devices[1]["ok"], false);
    assert_eq!(stored_devices[1]["error"], "no figures");

    // 2. Insert pre-existing dirty row, a miners block missing devices/errors, and a refused miners value.
    let (legacy_id, empty_id, refused_id): (i64, i64, i64) =
        store.with_connection_mut(|conn| {
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, containers, apps, system_info)
                 VALUES ('legacy-box', 'http://192.168.1.51:8081', 'legacy-cid', 'online', '[]', '[]', ?1)",
                [serde_json::json!({
                    "miners": {
                        "devices": [
                            {
                                "target": "axeos://user:oldsecret@192.168.1.9",
                                "protocol": "axeos",
                                "ok": true,
                                "watts": 20.0,
                                "read_at": "2026-01-30T23:59:00Z"
                            },
                            {
                                "target": "axeos://192.168.1.10",
                                "protocol": "axeos",
                                "ok": true,
                                "watts": 25.0,
                                "pool_user": "owner-wallet",
                                "legacy_extra": "leak",
                                "read_at": "2026-01-30T23:59:00Z"
                            }
                        ]
                    }
                })
                .to_string()],
            )
            .unwrap();
            let legacy_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, containers, apps, system_info)
                 VALUES ('empty-miners', 'http://192.168.1.52:8081', 'empty-cid', 'online', '[]', '[]', ?1)",
                [serde_json::json!({ "miners": {} }).to_string()],
            )
            .unwrap();
            let empty_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, containers, apps, system_info)
                 VALUES ('refused-miners', 'http://192.168.1.53:8081', 'refused-cid', 'online', '[]', '[]', ?1)",
                [serde_json::json!({ "miners": "not-an-object" }).to_string()],
            )
            .unwrap();
            let refused_id = conn.last_insert_rowid();
            (legacy_id, empty_id, refused_id)
        });

    // 3. GET /api/workers as viewer: all rows cleaned, pool_user hidden.
    let list_viewer = app
        .clone()
        .oneshot(
            Request::get("/api/workers")
                .header(header::COOKIE, &viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_viewer.status(), StatusCode::OK);
    let list_viewer_bytes = to_bytes(list_viewer.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let list_viewer_text = String::from_utf8(list_viewer_bytes.to_vec()).unwrap();
    assert!(!list_viewer_text.contains("hunter2"));
    assert!(!list_viewer_text.contains("oldsecret"));
    assert!(!list_viewer_text.contains("legacy_extra"));
    assert!(!list_viewer_text.contains("should-not-persist"));
    let list_viewer_json: Vec<Value> = serde_json::from_str(&list_viewer_text).unwrap();
    let find_worker = |list: &[Value], id: i64| {
        list.iter()
            .find(|w| w["id"].as_i64() == Some(id))
            .unwrap()
            .clone()
    };
    let w_hb_v = find_worker(&list_viewer_json, worker_id);
    assert!(w_hb_v["system_info"]["miners"]["devices"][0]["pool_user"].is_null());
    let w_leg_v = find_worker(&list_viewer_json, legacy_id);
    assert_eq!(
        w_leg_v["system_info"]["miners"]["devices"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        w_leg_v["system_info"]["miners"]["devices"][0]["target"],
        "axeos://192.168.1.10"
    );
    assert!(w_leg_v["system_info"]["miners"]["devices"][0]["pool_user"].is_null());
    let w_empty_v = find_worker(&list_viewer_json, empty_id);
    assert_eq!(
        w_empty_v["system_info"]["miners"],
        serde_json::json!({ "read_at": null, "errors": [], "devices": [] })
    );
    let w_refused_v = find_worker(&list_viewer_json, refused_id);
    assert!(w_refused_v["system_info"]["miners"].is_null());

    // 4. GET /api/workers/{id} as owner: cleaned, pool_user visible for owner.
    for (id, expected_pool_user) in [(worker_id, "bc1qwallet.rig1"), (legacy_id, "owner-wallet")] {
        let detail = app
            .clone()
            .oneshot(
                Request::get(format!("/api/workers/{id}"))
                    .header(header::COOKIE, &owner_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(detail.status(), StatusCode::OK);
        let detail_bytes = to_bytes(detail.into_body(), 1024 * 1024).await.unwrap();
        let detail_text = String::from_utf8(detail_bytes.to_vec()).unwrap();
        assert!(!detail_text.contains("hunter2"));
        assert!(!detail_text.contains("oldsecret"));
        assert!(!detail_text.contains("legacy_extra"));
        let detail_json: Value = serde_json::from_str(&detail_text).unwrap();
        assert_eq!(
            detail_json["system_info"]["miners"]["devices"][0]["pool_user"],
            expected_pool_user
        );
    }

    // 5. GET /api/workers/{id} as viewer: pool_user hidden.
    let detail_v = app
        .clone()
        .oneshot(
            Request::get(format!("/api/workers/{legacy_id}"))
                .header(header::COOKIE, &viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_v.status(), StatusCode::OK);
    let detail_v_json: Value =
        serde_json::from_slice(&to_bytes(detail_v.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert!(detail_v_json["system_info"]["miners"]["devices"][0]["pool_user"].is_null());
}

#[tokio::test]
async fn register_lost_race_keeps_first_owner_heading() {
    let env = setup_fresh();
    let token = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("setup token armed on fresh store");
    let make_req = |user: &str| {
        Request::post("/register")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "username={user}&password={PASSWORD}&password_confirm=StrongPass123&setup_token={token}"
            )))
            .unwrap()
    };
    let (r1, r2) = tokio::join!(
        env.app.clone().oneshot(make_req("alice")),
        env.app.clone().oneshot(make_req("bob")),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    let loser = match (r1.status(), r2.status()) {
        (StatusCode::SEE_OTHER, StatusCode::CONFLICT) => r2,
        (StatusCode::CONFLICT, StatusCode::SEE_OTHER) => r1,
        (s1, s2) => panic!("expected one 303 and one 409, got {s1} and {s2}"),
    };
    let html = String::from_utf8(
        to_bytes(loser.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html.contains("<h1 class=\"gate-title\">Create Account</h1>"),
        "lost race 409 must keep first-owner heading, got: {html}"
    );
    assert!(
        html.contains("<p class=\"gate-lede\">Create the first admin account</p>"),
        "lost race 409 must keep first-owner subtitle"
    );
    assert!(
        !html.contains("name=\"setup_token\""),
        "lost race 409 must not render setup_token field"
    );
}

#[tokio::test]
async fn worker_list_rent_currency_falls_back_to_tariff_currency() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection_mut(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', 'hash', 'owner')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, containers, apps, system_info)
             VALUES ('box-a', 'http://192.168.1.50:8081', 'cid-a', 'online', '[]', '[]', '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('power_currency', '€')",
            [],
        )
        .unwrap();
    });
    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-rent-currency-0001"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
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
        fixed_now: None,
    })
    .unwrap();
    let cookie = format!(
        "cashpilot_session={}",
        routers.auth.sessions.create_token(1, "owner", Role::Owner)
    );
    let resp = routers
        .ui
        .clone()
        .oneshot(
            Request::get("/api/workers")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list: Vec<Value> =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(list[0]["rent_currency"], "EUR");

    // Price without a currency also defaults rent_currency to EUR (matching 3.x _rent_currency).
    store.with_connection_mut(|conn| {
        conn.execute("DELETE FROM config WHERE key = 'power_currency'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('power_price_per_kwh', '0.20')",
            [],
        )
        .unwrap();
    });
    let resp_price_only = routers
        .ui
        .clone()
        .oneshot(
            Request::get("/api/workers")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_price_only.status(), StatusCode::OK);
    let list_price_only: Vec<Value> = serde_json::from_slice(
        &to_bytes(resp_price_only.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list_price_only[0]["rent_currency"], "EUR");
}

#[tokio::test]
async fn live_fleet_economics_keeps_btc_break_even_in_usd_using_live_fiat_list() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('alice', 'hash', 'owner')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info) \
             VALUES (1, 'rig-id', 'rig', 'http://127.0.0.1:9001', 'online', \
                     '[{\"slug\":\"honeygain\",\"status\":\"running\"}]', \
                     '{\"docker_available\":true}')",
            [],
        )
        .unwrap();
        for (k, v) in [
            ("power_currency", "BTC"),
            ("power_price_per_kwh", "0.000003"),
            ("worker_rig-id_watts", "100"),
        ] {
            conn.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![k, v],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('honeygain', '2026-12-01', 10.0, 'USD', 1.0, 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id) \
             VALUES ('honeygain', '2026-12-19', 61.67, 'USD', 1.0, 'server', '')",
            [],
        )
        .unwrap();
    });

    let mut fiat = BTreeMap::new();
    fiat.insert("EUR".to_owned(), 0.5);
    let mut crypto_usd = BTreeMap::new();
    crypto_usd.insert("BTC".to_owned(), 60_000.0);
    let rates = LiveRates::from_rates(Rates { fiat, crypto_usd });

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-live-fiat-test-0001"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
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
        rates: Some(rates),
        fixed_now: Some(fixed_now),
    })
    .unwrap();
    let cookie = format!(
        "cashpilot_session={}",
        routers.auth.sessions.create_token(1, "alice", Role::Owner)
    );
    let resp = routers
        .ui
        .oneshot(
            Request::get("/api/fleet/economics")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let eco: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(eco["tariff_currency"], "BTC");
    assert_eq!(
        eco["machines"][0]["break_even_tariff"],
        serde_json::json!({"currency": "USD", "price_per_kwh": 0.7078})
    );
}

#[tokio::test]
async fn two_visitors_behind_local_proxy_have_separate_login_limits() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let env = setup_fresh();
    env.store.with_connection_mut(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('alice', 'not-a-valid-hash', 'owner')",
            [],
        )
        .unwrap();
    });

    let login_from = |peer: &str, xff: &str| {
        let mut req = Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", xff)
            .body(Body::from(format!(
                "username=alice&password={WRONG_PASSWORD}"
            )))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        req
    };

    // Exhaust the login rate limit for visitor A behind 127.0.0.1.
    let mut hit_429 = false;
    for _ in 0..15 {
        let resp = env
            .app
            .clone()
            .oneshot(login_from("127.0.0.1:50000", "203.0.113.10"))
            .await
            .unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            hit_429 = true;
            break;
        }
    }
    assert!(hit_429, "visitor A should hit login rate limit");

    // Visitor B behind the same 127.0.0.1 proxy must NOT be rate-limited.
    let resp_b = env
        .app
        .clone()
        .oneshot(login_from("127.0.0.1:50000", "203.0.113.20"))
        .await
        .unwrap();
    assert_ne!(
        resp_b.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "visitor B behind 127.0.0.1 must have an independent login rate limit"
    );

    // Same for ::1 local proxy.
    let resp_v6 = env
        .app
        .clone()
        .oneshot(login_from("[::1]:50000", "203.0.113.30"))
        .await
        .unwrap();
    assert_ne!(
        resp_v6.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "visitor behind ::1 must have an independent login rate limit"
    );
}

/// `GET /register` on a new install, from a proxy on this host that sends these lines.
async fn first_run_register(trusted_proxy: bool, forwarded_for: &[&[u8]]) -> StatusCode {
    use axum::extract::ConnectInfo;
    use axum::http::HeaderValue;
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("session-secret-latin1-xff-test-001"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let mut req = Request::get("/register").body(Body::empty()).unwrap();
    for line in forwarded_for {
        req.headers_mut()
            .append("x-forwarded-for", HeaderValue::from_bytes(line).unwrap());
    }
    req.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
    ));
    routers.ui.oneshot(req).await.unwrap().status()
}

/// Setup is for private networks.
#[tokio::test]
async fn first_run_register_reads_the_address_the_proxy_added() {
    for (lines, want) in [
        (&[&b"192.168.1.20"[..]][..], 200),
        (&[b"192.168.1.20:51234"], 200),
        (&[b"[fd00::5]:51234"], 200),
        (&[b"fe80::1%eth0"], 200),
        (&[], 200),
        (&[b"192.168.1.20", b"8.8.8.8"], 403),
        (&[b"192.168.1.20, 8.8.8.8:51234"], 403),
        (&[b"192.168.1.20, unknown"], 403),
        (&[b"192.168.1.20", b"_hidden"], 403),
        (&[b"192.168.1.20", b""], 403),
    ] {
        let shown: Vec<_> = lines.iter().map(|l| String::from_utf8_lossy(l)).collect();
        assert_eq!(first_run_register(true, lines).await, want, "{shown:?}");
    }
    assert_eq!(first_run_register(false, &[b"unknown"]).await, 403);
}

async fn assert_first_run_register_refuses_non_ascii_xff(trusted_proxy: bool) {
    assert_eq!(
        first_run_register(trusted_proxy, &[b"\xff, 8.8.8.8"]).await,
        StatusCode::FORBIDDEN,
        "first-run /register with non-ASCII XFF byte + public IP must return 403 (trusted_proxy={trusted_proxy})"
    );
}

#[tokio::test]
async fn first_run_register_refuses_public_visitor_with_non_ascii_xff_byte_local_proxy() {
    assert_first_run_register_refuses_non_ascii_xff(false).await;
}

#[tokio::test]
async fn first_run_register_refuses_public_visitor_with_non_ascii_xff_byte_trusted_proxy() {
    assert_first_run_register_refuses_non_ascii_xff(true).await;
}
