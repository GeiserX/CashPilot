#![cfg(feature = "ssr")]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header, response::Parts},
};
use cashpilot_access_pages_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(
    method: &str,
    path: &str,
    role: Option<&str>,
    fixture: Value,
    language: &str,
) -> (Parts, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ACCEPT_LANGUAGE, language)
        .extension(Fixture(fixture));
    if let Some(role) = role {
        request = request.extension(Caller {
            uid: 0,
            role: role.into(),
        });
    }
    let response = routes()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert!(!parts.headers.contains_key(header::SET_COOKIE));
    let body = to_bytes(body, 128 * 1024).await.unwrap();
    (parts, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn missing_host_caller_and_unsupported_methods() {
    for (method, path) in [
        ("GET", "/login"),
        ("POST", "/login"),
        ("GET", "/register"),
        ("POST", "/register"),
        ("POST", "/logout"),
    ] {
        let (res, body) = send(
            method,
            path,
            None,
            json!({"has_any_users":false,"private_network":true}),
            "es",
        )
        .await;
        assert_eq!(res.status, 401);
        assert_eq!(body, r#"{"detail":"No autenticado"}"#);
    }
    for (method, path, allow) in [
        ("GET", "/logout", "POST"),
        ("HEAD", "/login", "GET, POST"),
        ("PUT", "/register", "GET, POST"),
    ] {
        let (res, _) = send(method, path, Some("owner"), json!({}), "en").await;
        assert_eq!(res.status, 405);
        assert_eq!(res.headers[header::ALLOW], allow);
    }
}

#[tokio::test]
async fn login_negotiates_language_and_only_displays_inert_controls() {
    let (res, html) = send(
        "GET",
        "/login",
        Some("anonymous"),
        json!({"base_path":"/demo/"}),
        "en;q=0.4, es-MX",
    )
    .await;
    assert_eq!(res.status, 200);
    assert_eq!(
        res.headers[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    for part in [
        "<!doctype html>",
        "lang=\"es\"",
        "Iniciar sesión - CashPilot",
        "action=\"/demo/login\"",
        "name=\"username\"",
        "name=\"password\"",
        "class=\"gate-panel\"",
    ] {
        assert!(html.contains(part), "{part}");
    }
    for part in ["setup_token", "password_confirm", "<script", "auth-error"] {
        assert!(!html.contains(part), "{part}");
    }
    assert_eq!(html.matches("<input").count(), 2);
    for tag in html
        .split('<')
        .filter(|tag| tag.starts_with("input ") || tag.starts_with("button "))
    {
        let attributes = tag.split('>').next().unwrap();
        assert!(attributes.contains("disabled"));
        assert!(!attributes.contains("value="));
    }
    let (res, html) = send("GET", "/login", Some("anonymous"), json!({}), "ar").await;
    assert_eq!(res.status, 200);
    assert!(
        html.split("<html ")
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap()
            .contains("dir=\"rtl\"")
    );
}

#[tokio::test]
async fn onboarding_precedes_role_redirect_and_only_owners_can_add_users() {
    for (path, role, users, location) in [
        ("/login", "owner", false, "/demo/onboarding"),
        ("/login", "viewer", true, "/demo/"),
        ("/register", "anonymous", true, "/demo/login"),
        ("/register", "writer", true, "/demo/login"),
        ("/register", "Owner", true, "/demo/login"),
    ] {
        let (res, _) = send(
            "GET",
            path,
            Some(role),
            json!({"base_path":"/demo","has_any_users":users}),
            "en",
        )
        .await;
        assert_eq!(res.status, 303);
        assert_eq!(res.headers[header::LOCATION], location);
    }
    let (res, html) = send(
        "GET",
        "/register",
        Some("owner"),
        json!({"base_path":"/demo"}),
        "es",
    )
    .await;
    assert_eq!(res.status, 200);
    for part in [
        "Añadir usuario - CashPilot",
        "Crear cuenta",
        "action=\"/demo/register\"",
        "href=\"/demo/login\"",
        "password_confirm",
    ] {
        assert!(html.contains(part), "{part}");
    }
    assert!(!html.contains("setup_token"));
    let (res, body) = send(
        "POST",
        "/register",
        Some("viewer"),
        json!({"has_any_users":true,"identity_outcome":"viewer_added"}),
        "es",
    )
    .await;
    assert_eq!(res.status, 403);
    assert_eq!(
        body,
        r#"{"detail":"Solo los propietarios pueden añadir usuarios"}"#
    );
}

#[tokio::test]
async fn first_setup_requires_a_trusted_network_decision_even_with_a_success_outcome() {
    for method in ["GET", "POST"] {
        let (res, body) = send(
            method,
            "/register",
            Some("anonymous"),
            json!({"has_any_users":false,"identity_outcome":"owner_created"}),
            "en",
        )
        .await;
        assert_eq!(res.status, 403);
        assert_eq!(
            body,
            r#"{"detail":"First-run setup only allowed from private networks"}"#
        );
    }
    let (res, html) = send(
        "GET",
        "/register",
        Some("anonymous"),
        json!({"has_any_users":false,"private_network":true}),
        "en",
    )
    .await;
    assert_eq!(res.status, 200);
    for part in [
        "Create the first admin account",
        "First account will be the owner",
        "name=\"setup_token\"",
        "password_confirm",
    ] {
        assert!(html.contains(part), "{part}");
    }
    assert!(!html.contains("href=\"/login\""));
}

#[tokio::test]
async fn login_failures_choose_the_correct_representation() {
    for (outcome, status, text) in [
        ("login_denied", 401, "Invalid username or password"),
        ("captcha_missing", 400, "Complete the CAPTCHA check"),
        ("captcha_rejected", 400, "Complete the CAPTCHA check"),
        (
            "captcha_unavailable",
            400,
            "The CAPTCHA check could not be completed",
        ),
    ] {
        let (res, html) = send(
            "POST",
            "/login",
            Some("anonymous"),
            json!({"identity_outcome":outcome}),
            "en",
        )
        .await;
        assert_eq!(res.status, status);
        assert!(html.contains("class=\"auth-error\"") && html.contains(text));
    }
    let (res, body) = send(
        "POST",
        "/login",
        Some("anonymous"),
        json!({"identity_outcome":"rate_limited"}),
        "es",
    )
    .await;
    assert_eq!(res.status, 429);
    assert_eq!(
        body,
        r#"{"detail":"Too many login attempts. Try again in a few minutes."}"#
    );
}

#[tokio::test]
async fn setup_errors_distinguish_json_from_a_lost_first_owner_race() {
    for (outcome, status, detail) in [
        (
            "setup_denied",
            403,
            "First-run setup requires the setup token printed in the server logs",
        ),
        (
            "setup_rearmed",
            403,
            "A setup token was just written to the container log.",
        ),
        (
            "setup_conflict",
            409,
            "An account already exists on this instance. Please log in.",
        ),
    ] {
        let (res, body) = send(
            "POST",
            "/register",
            Some("anonymous"),
            json!({"has_any_users":false,"private_network":true,"identity_outcome":outcome}),
            "en",
        )
        .await;
        assert_eq!(res.status, status);
        assert_eq!(body, json!({"detail":detail}).to_string());
    }
    let (res, html) = send(
        "POST",
        "/register",
        Some("anonymous"),
        json!({"has_any_users":false,"private_network":true,"identity_outcome":"owner_conflict"}),
        "en",
    )
    .await;
    assert_eq!(res.status, 409);
    assert!(html.contains("An account already exists"));
    assert!(html.contains("Create the first admin account"));
    assert!(html.contains("href=\"/login\""));
    assert!(!html.contains("setup_token"));
}

#[tokio::test]
async fn registration_errors_keep_the_right_form_and_subtitle() {
    for (outcome, message) in [
        ("invalid_username", "Username must be 3-32"),
        ("mismatch", "Passwords do not match"),
        ("too_short", "Password must be at least 10 characters"),
        ("taken", "Username already taken"),
    ] {
        for users in [true, false] {
            let (res, html) = send(
                "POST",
                "/register",
                Some("owner"),
                json!({"has_any_users":users,"private_network":true,"identity_outcome":outcome}),
                "en",
            )
            .await;
            assert_eq!(res.status, 400);
            assert!(html.contains(message));
            assert_eq!(html.contains("name=\"setup_token\""), !users);
            assert_eq!(html.contains("Add a new user"), users);
            assert!(!html.contains("Add a new user to this instance"));
        }
    }
}

#[tokio::test]
async fn redirects_are_scoped_to_the_operation_and_mount() {
    for (path, role, users, outcome, target) in [
        ("/login", "anonymous", true, "login_accepted", "/demo/"),
        (
            "/register",
            "anonymous",
            false,
            "owner_created",
            "/demo/setup",
        ),
        ("/register", "owner", true, "viewer_added", "/demo/settings"),
        ("/logout", "reader", true, "logout_complete", "/demo/login"),
    ] {
        let (res, body) = send("POST",path,Some(role),json!({"has_any_users":users,"private_network":true,"identity_outcome":outcome,"base_path":"/demo/"}),"en").await;
        assert_eq!(res.status, 303);
        assert_eq!(res.headers[header::LOCATION], target);
        assert!(body.is_empty());
    }
    let (res, _) = send(
        "POST",
        "/logout",
        Some("owner"),
        json!({"identity_outcome":"logout_complete","base_path":"/bad/../mount"}),
        "en",
    )
    .await;
    assert_eq!(res.status, 303);
    assert_eq!(res.headers[header::LOCATION], "/login");
}

#[tokio::test]
async fn no_default_or_cross_operation_success() {
    for (path, fixture) in [
        ("/login?identity_outcome=login_accepted", json!({})),
        ("/register", json!({"has_any_users":true})),
        ("/logout", json!({})),
        ("/login", json!({"identity_outcome":"unknown"})),
        ("/logout", json!({"identity_outcome":"login_accepted"})),
        (
            "/login",
            json!({"identity_outcome":{"login_accepted":null}}),
        ),
        ("/register", json!({"identity_outcome":"viewer_added"})),
        (
            "/register",
            json!({"has_any_users":true,"identity_outcome":"owner_created"}),
        ),
        (
            "/register",
            json!({"has_any_users":false,"private_network":true,"identity_outcome":"viewer_added"}),
        ),
    ] {
        let (res, body) = send("POST", path, Some("owner"), fixture, "en").await;
        assert_eq!(res.status, 503);
        assert!(!res.headers.contains_key(header::LOCATION));
        assert_eq!(body, r#"{"detail":"Service Unavailable"}"#);
    }
}

#[tokio::test]
async fn an_http_payload_cannot_supply_the_host_outcome() {
    let request = Request::post("/login")
        .extension(Caller {
            uid: 0,
            role: "anonymous".into(),
        })
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"identity_outcome":"login_accepted"}"#))
        .unwrap();
    let response = routes().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 503);
    assert!(!response.headers().contains_key(header::LOCATION));
}
