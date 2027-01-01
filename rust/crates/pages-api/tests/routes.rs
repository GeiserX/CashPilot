#![cfg(feature = "ssr")]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header, response::Parts},
};
use cashpilot_pages_api::{Caller, Fixture, navigation::Page, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(
    path: &str,
    role: Option<&str>,
    fixture: Value,
    headers: &[(&str, &str)],
) -> (Parts, String) {
    let mut builder = Request::get(path).extension(Fixture(fixture));
    if let Some(role) = role {
        builder = builder.extension(Caller {
            uid: 42,
            role: role.to_owned(),
        });
    }
    for &(key, value) in headers {
        builder = builder.header(key, value);
    }
    let response = routes()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    (parts, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn caller_is_required_even_for_first_run_in_the_synthetic_host() {
    for page in Page::ALL {
        let (res, body) = request(page.path(), None, json!({"has_any_users":false}), &[]).await;
        assert_eq!(res.status, 401);
        assert_eq!(body, r#"{"detail":"Not authenticated"}"#);
    }
}

#[tokio::test]
async fn owner_navigation_tracks_the_current_page_and_preserves_tab_order() {
    for path in [
        "/",
        "/fleet",
        "/catalog",
        "/payouts",
        "/activity",
        "/settings",
        "/setup",
    ] {
        let (res, html) = request(path, Some("owner"), json!({}), &[]).await;
        assert_eq!(res.status, 200, "{path}");
        assert_eq!(
            res.headers[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert_eq!(
            html.matches("aria-current=\"page\"").count(),
            usize::from(path == "/setup")
        );
        let nav = html
            .split_once("<nav ")
            .unwrap()
            .1
            .split_once("</nav>")
            .unwrap()
            .0;
        let hrefs: Vec<_> = nav
            .split("href=\"")
            .skip(1)
            .map(|a| a.split('"').next().unwrap())
            .collect();
        assert_eq!(
            hrefs,
            [
                "/",
                "/fleet",
                "/catalog",
                "/browsers",
                "/payouts",
                "/activity",
                "/settings"
            ]
        );
        assert_eq!(html.matches("href=\"/setup\"").count(), 1);
        assert!(html.contains("aria-label=\"Add service\""));
        assert_eq!(html.contains("topbar-add active"), path == "/setup");
        assert_eq!(html.contains("id=\"set-import\""), path == "/settings");
        let link = html
            .split("<a ")
            .find(|a| a.split('>').next().unwrap().contains(" active\""))
            .unwrap();
        assert!(link.contains(&format!("href=\"{path}\"")));
        assert!(link.contains(" active\""));
        assert!(html.contains("<script nonce=\""));
    }
}

#[tokio::test]
async fn other_roles_keep_setup_and_cannot_see_owner_links_or_follow_the_import_redirect() {
    for role in ["writer", "viewer", "reader", "fleet", "OWNER"] {
        for page in ["/", "/fleet", "/catalog", "/setup"] {
            let (res, html) = request(page, Some(role), json!({}), &[]).await;
            assert_eq!(res.status, 200);
            let nav = html
                .split_once("<nav ")
                .unwrap()
                .1
                .split_once("</nav>")
                .unwrap()
                .0;
            assert!(nav.contains("href=\"/setup\""));
            assert!(!html.contains("topbar-add"));
            for path in ["/settings", "/import", "/payouts", "/activity"] {
                assert!(!html.contains(&format!("href=\"{path}\"")));
            }
        }
        for path in ["/settings", "/import", "/payouts", "/activity"] {
            let (res, body) = request(
                path,
                Some(role),
                json!({"preferences":{"language":"ar"}}),
                &[("accept-language", "es")],
            )
            .await;
            assert_eq!(res.status, 403, "{role} {path}");
            assert_eq!(body, r#"{"detail":"Se requiere acceso de propietario"}"#);
            assert!(!res.headers.contains_key(header::LOCATION));
            assert!(!res.headers.contains_key(header::SET_COOKIE));
        }
    }
}

#[tokio::test]
async fn redirects_preserve_valid_mounts_and_reject_invalid_prefixes() {
    for (base, expected) in [
        ("/demo/", "/demo"),
        ("//invalid", ""),
        ("/a/../b", ""),
        ("", ""),
    ] {
        let fixture = json!({"base_path":base});
        let (res, body) = request("/import?ignored=1", Some("owner"), fixture.clone(), &[]).await;
        assert_eq!(res.status, 307);
        assert_eq!(res.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            res.headers[header::LOCATION],
            format!("{expected}/settings#set-import")
        );
        assert!(body.is_empty());
        let (res, _) = request("/onboarding", Some("owner"), fixture, &[]).await;
        assert_eq!(res.status, 303);
        assert_eq!(res.headers[header::LOCATION], format!("{expected}/login"));
    }
}

#[tokio::test]
async fn first_run_uses_the_catalog_and_request_locale_without_account_preferences() {
    let (res, html) = request(
        "/onboarding",
        Some("owner"),
        json!({
            "has_any_users": false, "base_path":"/demo",
            "preferences":{"theme":"dark","language":"es"}
        }),
        &[("accept-language", "ar")],
    )
    .await;
    assert_eq!(res.status, 200);
    assert!(html.contains("lang=\"ar\""));
    assert!(html.contains("dir=\"rtl\""));
    assert!(html.contains("مرحبًا بك في CashPilot"));
    assert!(html.contains("data-theme=\"classic\""));
    assert!(html.contains("data-theme-fallback"));
    assert!(html.contains("onboarding-provider-row"));
    assert!(html.contains("rel=\"noopener noreferrer\""));
    assert!(html.contains("href=\"/demo/setup\""));
    assert!(!html.contains("<nav"));
    assert!(!html.contains("<form"));
    assert!(!res.headers.contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn saved_language_and_theme_paint_the_shared_dashboard() {
    let (res, html) = request("/", Some("viewer"), json!({
        "base_path":"/demo", "preferences":{"theme":"sunrise","language":"es"},
        "dashboard":{"summary":{"total":12.5,"totalKnown":true,"displayCurrency":"EUR"},
            "services":[{"name":"<script>demo</script>","balance":0,"currency":"USD","status":"running"}]}
    }), &[("accept-language","ar"), ("cookie","cp-lang=fr")]).await;
    assert_eq!(res.status, 200);
    assert!(html.contains("data-theme=\"sunrise\""));
    assert!(html.contains("lang=\"es\""));
    assert!(html.contains("dir=\"ltr\""));
    assert!(html.contains("href=\"/demo/fleet\""));
    assert!(html.contains("Panel"));
    assert!(html.contains("lector"));
    assert!(html.contains("12,50 EUR"));
    assert!(html.contains("0,00 USD"));
    assert!(html.contains("&lt;script"));
    assert!(!html.contains("<script>"));
    let cookies: Vec<_> = res
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(cookies.len(), 2);
    assert!(cookies[0].contains("Max-Age=0; Path=/;"));
    assert_eq!(
        cookies[1],
        "cp-lang=es; Max-Age=31536000; Path=/demo; SameSite=lax"
    );
}

#[tokio::test]
async fn stale_preferences_fall_back_and_matching_language_is_not_rewritten() {
    for lang in ["retired", "es"] {
        let (res, html) = request(
            "/setup",
            Some("viewer"),
            json!({"preferences":{"theme":"old","language":lang}}),
            &[
                ("cookie", "cp-lang=ar; cp-lang=es"),
                ("accept-language", "fr"),
            ],
        )
        .await;
        assert_eq!(res.status, 200);
        assert!(html.contains("data-theme=\"classic\""));
        assert!(html.contains("Añadir servicios"));
        assert!(!res.headers.contains_key(header::SET_COOKIE));
    }
}

#[tokio::test]
async fn head_and_post_do_not_fall_through_to_page_rendering() {
    for method in ["HEAD", "POST"] {
        let response = routes()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/catalog")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 405);
        assert_eq!(response.headers()[header::ALLOW], "GET");
    }
}

#[tokio::test]
async fn shared_panels_render_one_localized_main_landmark() {
    let catalog = include_str!("../../catalog-ui/fixtures/catalog.json");
    let fleet = include_str!("../../fleet-ui/fixtures/screens.json");
    let preferences = include_str!("../../preferences-ui/fixtures/screens.json");
    for (path, input, class) in [
        ("/catalog", catalog, "cp-catalog"),
        ("/setup", catalog, "cp-catalog"),
        ("/fleet", fleet, "cp-fleet"),
        ("/activity", fleet, "cp-fleet"),
        ("/settings", preferences, "cp-preferences"),
        ("/payouts", preferences, "cp-preferences"),
    ] {
        let data: Value = serde_json::from_str(input).unwrap();
        let (res, html) = request(
            path,
            Some("owner"),
            json!({"screen":data,"preferences":{"language":"ar"}}),
            &[],
        )
        .await;
        assert_eq!(res.status, 200);
        assert_eq!(html.matches("<main ").count(), 1, "{path}");
        // Leptos may serialize class after the ordinary HTML attributes.
        let attributes = html
            .split_once("<main ")
            .unwrap()
            .1
            .split_once('>')
            .unwrap()
            .0;
        for expected in [
            format!("class=\"{class}\""),
            "dir=\"rtl\"".into(),
            "lang=\"ar\"".into(),
        ] {
            assert!(
                attributes
                    .split_ascii_whitespace()
                    .any(|part| part == expected),
                "{path}: {attributes}"
            );
        }
    }
}

#[tokio::test]
async fn setup_query_filters_are_not_authority() {
    let fixture = json!({"screen":[{"slug":"alpha","name":"Alpha","manual_only":false}],"base_path":"/panel"});
    let path = "/setup?q=Alpha&service=alpha&can_setup=true";
    let (_, owner) = request(path, Some("owner"), fixture.clone(), &[]).await;
    assert!(owner.contains("value=\"Alpha\""));
    assert!(owner.contains("name=\"service\""));
    assert!(owner.contains("action=\"/panel/setup\""));
    let (_, viewer) = request(path, Some("viewer"), fixture, &[]).await;
    assert!(!viewer.contains("name=\"service\""));
}

#[tokio::test]
async fn first_run_shows_the_manual_referral_code_to_type_and_copy() {
    let (res, html) = request(
        "/onboarding",
        Some("owner"),
        json!({"has_any_users": false}),
        &[],
    )
    .await;
    assert_eq!(res.status, 200);
    // Dawn's link cannot fill in the code (services/depin/dawn.yml).
    assert!(
        !html.contains("onboarding.providers.code"),
        "a message key reached the page"
    );
    assert!(html.contains("<code>2QLQV97F</code>"));
    assert!(html.contains("data-code=\"2QLQV97F\""));
    assert!(html.contains("data-action=\"copyReferralCode\""));
}

#[tokio::test]
async fn an_owner_can_submit_setup_with_every_service_unchecked() {
    let fixture = json!({"screen":{"services":[{"slug":"alpha","name":"Alpha","manual_only":false}],"service":["alpha"]}});
    let checked =
        |html: &str| html.split("name=\"service\"").count() == 2 && html.contains(" checked");
    let (_, first) = request("/setup", Some("owner"), fixture.clone(), &[]).await;
    assert!(first.contains("name=\"picked\""));
    assert!(
        checked(&first),
        "the fixture default is kept on a first visit"
    );
    let (_, cleared) = request("/setup?picked=1", Some("owner"), fixture, &[]).await;
    assert!(cleared.contains("name=\"service\""));
    assert!(
        !cleared.contains(" checked"),
        "an empty submission clears the default"
    );
}

#[tokio::test]
async fn avatar_escapes_account_text_and_uses_unicode_initial() {
    let (res, html) = request(
        "/",
        Some("viewer"),
        json!({"username":"álix <a> & \"test\""}),
        &[("cookie", "cp-lang=es")],
    )
    .await;
    assert_eq!(res.status, 200);
    assert!(
        html.contains(r#"class="avatar-dropdown-name">álix &lt;a&gt; &amp; &#34;test&#34;</span>"#)
    );
    assert!(html.contains(">Á</button>"));
    assert!(html.contains(r#"value="es" lang="es" dir="ltr" selected"#));
    assert!(!html.contains("álix <a>"));
}

#[tokio::test]
async fn review_refusal_and_page_use_their_3x_cookie_sources() {
    let fields = [
        ("cookie", "cp-lang=es"),
        ("cookie", "session=x"),
        ("accept-language", "en"),
    ];
    let (res, body) = request("/settings", Some("viewer"), json!({}), &fields).await;
    assert_eq!(res.status, 403);
    assert_eq!(body, r#"{"detail":"Owner access required"}"#);
    let (res, html) = request("/setup", Some("viewer"), json!({}), &fields).await;
    assert_eq!(res.status, 200);
    assert!(html.contains("Añadir servicios"));
}

#[tokio::test]
async fn pass2_quoted_language_only_applies_to_rendered_page() {
    let fields = [("cookie", r#"cp-lang="es""#), ("accept-language", "en")];
    let (res, body) = request("/settings", Some("viewer"), json!({}), &fields).await;
    assert_eq!(res.status, 403);
    assert_eq!(body, r#"{"detail":"Owner access required"}"#);
    let (res, html) = request("/setup", Some("viewer"), json!({}), &fields).await;
    assert_eq!(res.status, 200);
    assert!(html.contains("Añadir servicios"));
}

async fn request_raw(
    path: &str,
    role: Option<&str>,
    fixture: Value,
    headers: &[(&str, axum::http::HeaderValue)],
) -> (Parts, String) {
    let mut builder = Request::get(path).extension(Fixture(fixture));
    if let Some(role) = role {
        builder = builder.extension(Caller {
            uid: 42,
            role: role.to_owned(),
        });
    }
    for (key, value) in headers {
        builder = builder.header(*key, value.clone());
    }
    let response = routes()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    (parts, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn latin1_cookie_and_bare_cp_lang_match_3x_middleware_and_starlette() {
    // Latin-1 non-ASCII sibling cookie (0xE9 = é) must not cause cp-lang=es to be dropped.
    let latin1_cookie = axum::http::HeaderValue::from_bytes(b"other=\xe9; cp-lang=es").unwrap();
    let accept_en = axum::http::HeaderValue::from_static("en");
    let (res, body) = request_raw(
        "/settings",
        Some("viewer"),
        json!({}),
        &[
            ("cookie", latin1_cookie.clone()),
            ("accept-language", accept_en.clone()),
        ],
    )
    .await;
    assert_eq!(res.status, 403);
    assert_ne!(
        body, r#"{"detail":"Owner access required"}"#,
        "Latin-1 cookie header must resolve cp-lang=es on refusal, got {body}"
    );
    let (res, html) = request_raw(
        "/setup",
        Some("viewer"),
        json!({}),
        &[
            ("cookie", latin1_cookie),
            ("accept-language", accept_en.clone()),
        ],
    )
    .await;
    assert_eq!(res.status, 200);
    assert!(
        html.contains("Añadir servicios"),
        "Latin-1 cookie header must resolve cp-lang=es on rendered page"
    );

    // A final bare `cp-lang` clears an earlier `cp-lang=es` in LocaleMiddleware (refusal),
    // while Starlette's cookie_parser on rendered pages treats bare names as key="" and keeps cp-lang=es.
    let bare = axum::http::HeaderValue::from_static("cp-lang=es; cp-lang");
    let (res, body) = request_raw(
        "/settings",
        Some("viewer"),
        json!({}),
        &[
            ("cookie", bare.clone()),
            ("accept-language", accept_en.clone()),
        ],
    )
    .await;
    assert_eq!(res.status, 403);
    assert_eq!(
        body, r#"{"detail":"Owner access required"}"#,
        "final bare cp-lang must clear earlier cp-lang=es on refusal"
    );
    let (res, html) = request_raw(
        "/setup",
        Some("viewer"),
        json!({}),
        &[("cookie", bare), ("accept-language", accept_en.clone())],
    )
    .await;
    assert_eq!(res.status, 200);
    assert!(
        html.contains("Añadir servicios"),
        "Starlette cookie_parser on rendered page must keep cp-lang=es across bare cp-lang"
    );

    // Quoted cookie with Latin-1 sibling still works on rendered pages.
    let quoted_latin1 = axum::http::HeaderValue::from_bytes(b"other=\xe9; cp-lang=\"es\"").unwrap();
    let (res, html) = request_raw(
        "/setup",
        Some("viewer"),
        json!({}),
        &[("cookie", quoted_latin1), ("accept-language", accept_en)],
    )
    .await;
    assert_eq!(res.status, 200);
    assert!(html.contains("Añadir servicios"));
}
