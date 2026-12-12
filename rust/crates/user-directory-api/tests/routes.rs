use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_user_directory_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn fixture() -> Value {
    json!({"users":[
        {"id":10,"username":"sample-b","role":"viewer","extra":"drop"},
        {"id":2,"username":"sample-a","role":"owner","created_at":"2025-01-01 00:00:00"}
    ]})
}

async fn send(
    app: &Router,
    fixture: &Value,
    caller: Option<(i64, &str)>,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(fixture.clone()));
    if let Some((uid, role)) = caller {
        request = request.extension(Caller {
            uid,
            role: role.to_owned(),
        });
    }
    let body = if method == "PATCH" {
        request = request.header("content-type", "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn replay_readme() {
    let example = include_str!("../README.md")
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let scenario: Value = serde_json::from_str(example).unwrap();
    let app = routes();
    for step in scenario["steps"].as_array().unwrap() {
        let caller = &step["caller"];
        let (status, response) = send(
            &app,
            &scenario["fixture"],
            Some((
                caller["uid"].as_i64().unwrap(),
                caller["role"].as_str().unwrap(),
            )),
            step["method"].as_str().unwrap(),
            step["path"].as_str().unwrap(),
            step["body"].clone(),
        )
        .await;
        assert_eq!(step["status"], status);
        assert_eq!(step["response"], response);
    }
}

#[tokio::test]
async fn all_operations_require_an_owner() {
    let app = routes();
    let f = fixture();
    for (caller, status, detail) in [
        (None, 401, "Not authenticated"),
        (Some((1, "reader")), 403, "Read-only token"),
        (
            Some((1, "fleet")),
            403,
            "The fleet key only enrolls workers",
        ),
        (Some((1, "viewer")), 403, "Owner access required"),
        (Some((1, "writer")), 403, "Owner access required"),
        (Some((1, "unknown")), 403, "Owner access required"),
    ] {
        for (method, path) in [
            ("GET", "/api/users"),
            ("PATCH", "/api/users/10"),
            ("DELETE", "/api/users/10"),
        ] {
            assert_eq!(
                send(&app, &f, caller, method, path, json!({"role":"writer"})).await,
                (status, json!({"detail":detail}))
            );
        }
    }
    assert_eq!(
        send(&app, &f, None, "PATCH", "/api/users/invalid", json!({}))
            .await
            .0,
        401
    );
}

async fn owner(app: &Router, uid: i64, method: &str, path: &str, body: Value) -> (u16, Value) {
    send(app, &fixture(), Some((uid, "owner")), method, path, body).await
}

#[tokio::test]
async fn public_projection_orders_ids_and_deletion_survives_repeated_fixture() {
    let app = routes();
    let expected = json!([
        {"id":2,"username":"sample-a","role":"owner","created_at":"2025-01-01 00:00:00"},
        {"id":10,"username":"sample-b","role":"viewer"}
    ]);
    assert_eq!(
        owner(&app, 0, "GET", "/api/users", Value::Null).await,
        (200, expected.clone())
    );
    assert_eq!(
        owner(&app, 2, "DELETE", "/api/users/10", Value::Null).await,
        (200, json!({"status":"deleted"}))
    );
    assert_eq!(
        owner(&app, 2, "DELETE", "/api/users/10", Value::Null).await,
        (404, json!({"detail":"User not found"}))
    );
    assert_eq!(
        owner(&app, 2, "GET", "/api/users", Value::Null).await,
        (200, json!([expected[0]]))
    );
    assert_eq!(
        owner(&routes(), 2, "GET", "/api/users", Value::Null).await,
        (200, expected)
    );
}

#[tokio::test]
async fn role_decisions_follow_lookup_order_and_current_owner_count() {
    let app = routes();
    for (uid, id, role, status, detail) in [
        (2, 99, "Owner", 400, "Role must be viewer, writer, or owner"),
        (0, 99, "owner", 404, "User not found"),
        (99, 99, "viewer", 404, "User not found"),
        (
            0,
            10,
            "owner",
            403,
            "Sign in to the dashboard as an owner to make someone an owner",
        ),
        (
            -1,
            2,
            "owner",
            403,
            "Sign in to the dashboard as an owner to make someone an owner",
        ),
        (2, 2, "writer", 400, "Cannot demote yourself"),
        (0, 2, "writer", 400, "Cannot remove the last owner"),
    ] {
        assert_eq!(
            owner(
                &app,
                uid,
                "PATCH",
                &format!("/api/users/{id}"),
                json!({"role":role})
            )
            .await,
            (status, json!({"detail":detail}))
        );
    }
    for (uid, id, role) in [
        (0, 10, "writer"),
        (2, 2, "owner"),
        (2, 10, "owner"),
        (10, 2, "viewer"),
    ] {
        assert_eq!(
            owner(
                &app,
                uid,
                "PATCH",
                &format!("/api/users/{id}"),
                json!({"role":role,"ignored":true})
            )
            .await,
            (200, json!({"status":"updated"}))
        );
    }
    assert_eq!(
        owner(&app, 0, "PATCH", "/api/users/10", json!({"role":"viewer"})).await,
        (400, json!({"detail":"Cannot remove the last owner"}))
    );
    let (_, users) = owner(&app, 10, "GET", "/api/users", Value::Null).await;
    assert_eq!(users[0]["role"], "viewer");
    assert_eq!(users[1]["role"], "owner");
}

#[tokio::test]
async fn delete_checks_self_before_lookup_and_has_no_demotion_guard() {
    let app = routes();
    for uid in [2, 99] {
        assert_eq!(
            owner(
                &app,
                uid,
                "DELETE",
                &format!("/api/users/{uid}"),
                Value::Null
            )
            .await,
            (400, json!({"detail":"Cannot delete yourself"}))
        );
    }
    assert_eq!(
        owner(&app, 0, "DELETE", "/api/users/2", Value::Null).await,
        (200, json!({"status":"deleted"}))
    );
    assert_eq!(
        owner(&app, 0, "PATCH", "/api/users/2", json!({"role":"writer"}))
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn validation_errors_have_locations_and_do_not_echo_input() {
    let app = routes();
    for (body, kind, loc) in [
        (json!({"extra":"drop"}), "missing", json!(["body", "role"])),
        (json!({"role":42}), "string_type", json!(["body", "role"])),
        (json!(["drop"]), "model_attributes_type", json!(["body"])),
        (Value::Null, "missing", json!(["body"])),
    ] {
        let (status, response) = owner(&app, 2, "PATCH", "/api/users/10", body).await;
        assert_eq!(status, 422);
        assert_eq!(response["detail"][0]["type"], kind);
        assert_eq!(response["detail"][0]["loc"], loc);
        assert!(!response.to_string().contains("drop"));
    }
    for method in ["PATCH", "DELETE"] {
        let (status, response) = owner(
            &app,
            2,
            method,
            "/api/users/invalid",
            json!({"role":"writer"}),
        )
        .await;
        assert_eq!(status, 422);
        assert_eq!(response["detail"][0]["loc"], json!(["path", "user_id"]));
    }
}

#[tokio::test]
async fn translated_role_error_requires_current_source_stamp() {
    let mut f = fixture();
    let app = routes();
    let key = "api.role_must_viewer_writer_owner";
    let english = "Role must be viewer, writer, or owner";
    let spanish = "El rol debe ser viewer, writer u owner";
    f["locale"] = json!("es");
    for (stamp, expected) in [
        (cashpilot_i18n::source_hash(english), spanish),
        ("stale".to_owned(), english),
    ] {
        f["translations"] = json!({(key):{"text":spanish,"source":stamp}});
        assert_eq!(
            send(
                &app,
                &f,
                Some((2, "owner")),
                "PATCH",
                "/api/users/10",
                json!({"role":"boss"})
            )
            .await,
            (400, json!({"detail":expected}))
        );
    }
}
