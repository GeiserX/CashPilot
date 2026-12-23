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
    (
        "honeygain",
        "https://dashboard.honeygain.com/ref/SERGIB4014",
        "",
    ),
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
    ("repocket", "https://link.repocket.com/b1zM", ""),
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
        "username=alice&password=StrongPass123&password_confirm=DifferentPass123&setup_token={token}"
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
                    "username=alice&password=StrongPass123&password_confirm=StrongPass123&setup_token=+{token}+"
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
                    "username=alice&password=StrongPass123&password_confirm=StrongPass123&setup_token={token}"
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
                .body(Body::from(
                    "username=bob&password=StrongPass123&password_confirm=Mismatch123&setup_token=SHOULD-NOT-ECHO",
                ))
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
