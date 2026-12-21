use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_supporter_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: Option<&str> = Some("owner");
const SAVE: &str = r#"{"save":true}"#;

fn empty() -> Value {
    json!({"supporter":false,"name":null,"issued":null,"stored":false})
}

fn candidate() -> Value {
    json!({"candidate":{"verified":true,"issued":"2024-02-29","name":"  Demo\t\u{202e} A\0  "}})
}

fn saved() -> Value {
    json!({"supporter":true,"name":"Demo A","issued":"2024-02-29","stored":true})
}

async fn check(
    app: &Router,
    method: &str,
    role: Option<&str>,
    fixture: Option<Value>,
    body: &str,
    status: u16,
    expected: Value,
) {
    let mut request = Request::builder().method(method).uri("/api/supporter-key");
    if let Some(role) = role {
        request = request.extension(Caller {
            uid: 1,
            username: "owner".into(),
            role: role.into(),
        });
    }
    if let Some(fixture) = fixture {
        request = request.extension(Fixture(fixture));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), status, "{method} {role:?}");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
}

#[tokio::test]
async fn roles_precede_input_checks_and_never_change_state() {
    let app = routes();
    for (role, status, detail) in [
        (None, 401, "Not authenticated"),
        (Some("reader"), 403, "Read-only token"),
        (Some("fleet"), 403, "The fleet key only enrolls workers"),
        (Some("writer"), 403, "Owner access required"),
        (Some("viewer"), 403, "Owner access required"),
        (Some("unknown"), 403, "Owner access required"),
    ] {
        for method in ["GET", "PUT", "DELETE"] {
            check(
                &app,
                method,
                role,
                Some(json!(false)),
                "{",
                status,
                json!({"detail":detail}),
            )
            .await;
        }
    }
    check(
        &app,
        "PUT",
        Some("writer"),
        Some(candidate()),
        SAVE,
        403,
        json!({"detail":"Owner access required"}),
    )
    .await;
    check(&app, "GET", OWNER, None, "", 200, empty()).await;
    check(
        &app,
        "POST",
        OWNER,
        None,
        "",
        405,
        json!({"detail":"Method Not Allowed"}),
    )
    .await;
}

#[tokio::test]
async fn save_replace_and_clear_across_clones() {
    let app = routes();
    check(&app, "GET", OWNER, Some(candidate()), "", 200, empty()).await;
    check(&app, "PUT", OWNER, Some(candidate()), SAVE, 200, saved()).await;
    check(
        &app,
        "DELETE",
        Some("viewer"),
        None,
        "",
        403,
        json!({"detail":"Owner access required"}),
    )
    .await;
    check(&app, "GET", OWNER, None, "", 200, saved()).await;
    let anonymous = json!({"candidate":{"verified":true,"issued":"2026-01-02"}});
    check(
        &app,
        "PUT",
        OWNER,
        Some(anonymous),
        SAVE,
        200,
        json!({"stored":true,"supporter":true,"issued":"2026-01-02","name":null}),
    )
    .await;
    for method in ["DELETE", "DELETE", "GET"] {
        check(&app, method, OWNER, None, "", 200, empty()).await;
    }
}

#[tokio::test]
async fn source_field_accepts_only_a_boolean_save_intent_with_a_candidate() {
    let app = routes();
    let intent = r#"{"key":true}"#;
    let invalid =
        json!({"detail":"This is not a valid supporter key. Paste the whole key you were sent."});
    check(&app, "PUT", OWNER, None, intent, 400, invalid.clone()).await;
    for body in [
        r#"{"key":false}"#,
        r#"{"key":1}"#,
        r#"{"key":"true"}"#,
        r#"{"key":true,"save":true}"#,
        r#"{"key":true,"key":true}"#,
        r#"{"key":true,"name":"Override"}"#,
    ] {
        check(
            &app,
            "PUT",
            OWNER,
            Some(candidate()),
            body,
            400,
            invalid.clone(),
        )
        .await;
    }
    check(&app, "GET", OWNER, None, "", 200, empty()).await;
    check(&app, "PUT", OWNER, Some(candidate()), intent, 200, saved()).await;
    check(&app, "PUT", OWNER, None, intent, 400, invalid).await;
    check(&app, "GET", OWNER, None, "", 200, saved()).await;
}

#[tokio::test]
async fn stale_preference_is_removable_and_never_reseeded() {
    let app = routes();
    let stale = json!({"initial":{"verified":false,"name":"Hidden","issued":"2026-01-01"}});
    check(
        &app,
        "GET",
        OWNER,
        Some(stale.clone()),
        "",
        200,
        json!({"stored":true,"supporter":false,"issued":null,"name":null}),
    )
    .await;
    check(&app, "DELETE", OWNER, Some(stale.clone()), "", 200, empty()).await;
    check(&app, "GET", OWNER, Some(stale), "", 200, empty()).await;
}

#[tokio::test]
async fn synthetic_names_are_limited_by_unicode_scalar_count() {
    let long = json!({"initial":{"verified":true,"issued":"2026-12-09","name":"Ω".repeat(75)}});
    check(
        &routes(),
        "GET",
        OWNER,
        Some(long),
        "",
        200,
        json!({"stored":true,"supporter":true,"issued":"2026-12-09","name":"Ω".repeat(64)}),
    )
    .await;
    let blank =
        json!({"candidate":{"verified":true,"issued":"2026-12-09","name":"\u{200d} \n\u{1c}"}});
    check(
        &routes(),
        "PUT",
        OWNER,
        Some(blank),
        SAVE,
        200,
        json!({"stored":true,"supporter":true,"issued":"2026-12-09","name":null}),
    )
    .await;
}

#[tokio::test]
async fn invalid_saves_do_not_reuse_observations_or_mutate_the_view() {
    let app = routes();
    check(&app, "PUT", OWNER, Some(candidate()), SAVE, 200, saved()).await;
    let invalid =
        json!({"detail":"This is not a valid supporter key. Paste the whole key you were sent."});
    for fixture in [
        None,
        Some(json!({})),
        Some(json!([])),
        Some(json!({"candidate":[true,null,"2024-02-29"]})),
        Some(json!({"initial":{"verified":true,"issued":"2024-02-29"}})),
        Some(json!({"candidate":{"verified":false,"issued":"2024-02-29"}})),
        Some(json!({"candidate":{"verified":true}})),
        Some(json!({"candidate":{"verified":"true","issued":"2024-02-29"}})),
        Some(json!({"candidate":{"verified":true,"issued":"2023-02-29"}})),
        Some(json!({"candidate":{"verified":true,"issued":"0000-01-01"}})),
        Some(json!({"candidate":{"verified":true,"issued":"2024-2-9"}})),
        Some(json!({"candidate":{"verified":true,"issued":"2024-02-29","name":4}})),
        Some(json!({"candidate":{"verified":true,"issued":"2024-02-29","extra":true}})),
    ] {
        check(&app, "PUT", OWNER, fixture, SAVE, 400, invalid.clone()).await;
    }
    for body in [
        "",
        "{",
        "{}",
        "[true]",
        r#"{"save":false}"#,
        r#"{"save":true,"save":true}"#,
        r#"{"save":true,"verified":true}"#,
        r#"{"save":true,"name":"Override"}"#,
    ] {
        check(
            &app,
            "PUT",
            OWNER,
            Some(json!({"candidate":{"verified":true,"issued":"2025-01-01"}})),
            body,
            400,
            invalid.clone(),
        )
        .await;
    }
    check(&app, "DELETE", OWNER, None, "{}", 400, invalid).await;
    check(&app, "GET", OWNER, None, "", 200, saved()).await;
}

#[tokio::test]
async fn localized_owner_guard_without_server_middleware() {
    let app = routes();
    for (role, detail) in [
        (None, "No autenticado"),
        (Some("reader"), "Token de solo lectura"),
        (
            Some("fleet"),
            "La clave de flota solo sirve para dar de alta workers",
        ),
        (Some("viewer"), "Se requiere acceso de propietario"),
    ] {
        let mut req = Request::get("/api/supporter-key")
            .header("accept-language", "en")
            .header("cookie", "cp-lang=es");
        if let Some(role) = role {
            req = req.extension(Caller {
                uid: 1,
                username: "viewer".into(),
                role: role.into(),
            });
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), if role.is_some() { 403 } else { 401 });
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"detail":detail})
        );
    }
}
