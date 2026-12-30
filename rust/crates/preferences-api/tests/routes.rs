//! Disposable fixtures only. All requests stay inside Tower.
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use cashpilot_preferences_api::{Caller, CollectionIntent, PreferencesUpdate, Store, routes};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tower::ServiceExt;

const PREFS: &str = "/api/preferences";
const MODE: &str = "/api/mode";

fn fixture() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let db = Connection::open(path).unwrap();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    db.execute_batch(
        "INSERT INTO users(id, username, password) VALUES (7, 'fixture-a', ''), (9, 'fixture-b', '');"
    ).unwrap();
    (dir, db)
}

fn as_user(app: &Router, uid: i64, role: &str) -> Router {
    app.clone().layer(Extension(Caller {
        uid,
        role: role.into(),
    }))
}

async fn send(app: &Router, method: &str, path: &str, body: &str) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn payload(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap()).unwrap()
}

async fn get(app: &Router, path: &str) -> Value {
    payload(send(app, "GET", path, "").await, StatusCode::OK).await
}

async fn save(app: &Router, patch: Value, collect: Option<i64>) {
    let response = send(app, "POST", PREFS, &patch.to_string()).await;
    assert_eq!(
        response
            .extensions()
            .get::<CollectionIntent>()
            .map(|i| i.uid),
        collect
    );
    assert_eq!(
        payload(response, StatusCode::OK).await,
        json!({"status":"saved"})
    );
}

fn defaults() -> Value {
    json!({
        "setup_mode":"fresh", "selected_categories":"[]", "timezone":"UTC",
        "setup_completed":false, "theme":null, "language":null
    })
}

#[test]
fn store_marks_existing_rows_only_and_merges_disjoint_saves() {
    let (_dir, db) = fixture();
    let store = Store::new(&db);
    store.mark_setup_completed(7).unwrap();
    assert_eq!(store.get(7).unwrap(), None);
    store
        .save(
            7,
            &PreferencesUpdate {
                setup_mode: Some("monitoring"),
                language: Some("es"),
                ..Default::default()
            },
        )
        .unwrap();
    store.mark_setup_completed(7).unwrap();
    store
        .save(
            7,
            &PreferencesUpdate {
                theme: Some("classic"),
                ..Default::default()
            },
        )
        .unwrap();
    let row = store.get(7).unwrap().unwrap();
    assert_eq!(row.setup_completed, 1);
    assert_eq!(row.setup_mode, "monitoring");
    assert_eq!(row.language.as_deref(), Some("es"));
    assert_eq!(row.theme.as_deref(), Some("classic"));
    assert_eq!(store.get(9).unwrap(), None);
}

#[tokio::test]
async fn caller_is_required_before_validation_on_all_three_operations() {
    let (_dir, db) = fixture();
    let app = routes(db);
    for (client, status, detail) in [
        (app.clone(), StatusCode::UNAUTHORIZED, "Not authenticated"),
        (
            as_user(&app, 7, "reader"),
            StatusCode::FORBIDDEN,
            "Read-only token",
        ),
        (
            as_user(&app, 7, "fleet"),
            StatusCode::FORBIDDEN,
            "The fleet key only enrolls workers",
        ),
    ] {
        for (method, path) in [("GET", PREFS), ("POST", PREFS), ("GET", MODE)] {
            let response = send(
                &client,
                method,
                path,
                r#"{"uid":7,"role":"owner","theme":42}"#,
            )
            .await;
            assert_eq!(payload(response, status).await, json!({"detail":detail}));
        }
    }
    let admin = as_user(&app, 0, "owner");
    assert_eq!(
        get(&admin, MODE).await,
        json!({"docker":false, "mode":"ui"})
    );
    assert_eq!(get(&admin, PREFS).await, defaults());
    let response = send(&admin, "POST", PREFS, r#"{"setup_completed":true}"#).await;
    assert!(response.extensions().get::<CollectionIntent>().is_none());
    assert_eq!(
        payload(response, StatusCode::BAD_REQUEST).await,
        json!({"detail":"API-key sessions have no preferences to save"})
    );
}

#[tokio::test]
async fn empty_object_creates_the_full_row_and_survives_reopening() {
    let (dir, db) = fixture();
    let viewer = as_user(&routes(db), 7, "viewer");
    assert_eq!(get(&viewer, PREFS).await, defaults());
    save(&viewer, json!({}), None).await;
    let row = get(&viewer, PREFS).await;
    let timestamp = row["created_at"].as_str().unwrap();
    assert_eq!(timestamp.len(), 19);
    assert_eq!(
        row,
        json!({
            "user_id":7, "setup_mode":"fresh", "selected_categories":"[]", "timezone":"UTC",
            "setup_completed":0, "theme":null, "language":null,
            "created_at":timestamp, "updated_at":timestamp
        })
    );
    drop(viewer);
    let reopened = Connection::open(dir.path().join("synthetic.db")).unwrap();
    assert_eq!(
        get(&as_user(&routes(reopened), 7, "viewer"), PREFS).await,
        row
    );
}

#[tokio::test]
async fn partial_updates_preserve_opaque_strings_and_isolate_callers() {
    let (_dir, db) = fixture();
    let app = routes(db);
    let first = as_user(&app, 7, "viewer");
    let second = as_user(&app, 9, "writer");
    save(
        &first,
        json!({
            "setup_mode":"mixed", "selected_categories":"[\"compute\"]",
            "timezone":"Europe/Madrid", "language":"pt-BR", "setup_completed":true,
            "user_id":9, "role":"owner"
        }),
        None,
    )
    .await;
    assert_eq!(get(&second, PREFS).await, defaults());
    save(&second, json!({"language":"auto", "theme":"sunrise"}), None).await;
    save(
        &first,
        json!({"theme":"warm", "setup_completed":null, "language":null}),
        None,
    )
    .await;
    let row = get(&first, PREFS).await;
    assert_eq!(row["user_id"], 7);
    assert_eq!(row["theme"], "warm");
    assert_eq!(row["language"], "pt-BR");
    assert_eq!(row["setup_completed"], 1);
    assert_eq!(row["setup_mode"], "mixed");
    assert_eq!(row["timezone"], "Europe/Madrid");
    assert_eq!(row["selected_categories"], r#"["compute"]"#);
    save(
        &first,
        json!({
            "theme":null, "language":"auto", "timezone":"", "selected_categories":"",
            "setup_completed":false
        }),
        None,
    )
    .await;
    let changed = get(&first, PREFS).await;
    assert!(changed["language"].is_null());
    assert_eq!(changed["theme"], "warm");
    assert_eq!(changed["setup_completed"], 0);
    assert_eq!(changed["timezone"], "");
    assert_eq!(changed["selected_categories"], "");
    assert_eq!(changed["created_at"], row["created_at"]);
    let other = get(&second, PREFS).await;
    assert_eq!(other["theme"], "sunrise");
    assert!(other["language"].is_null());
}

#[tokio::test]
async fn only_successful_explicit_completion_by_owner_or_writer_signals_collection() {
    let (_dir, db) = fixture();
    let app = routes(db);
    for role in ["owner", "writer", "viewer"] {
        let client = as_user(&app, 7, role);
        let intent = (role != "viewer").then_some(7);
        for flag in [json!(true), json!(1), json!("YeS")] {
            save(&client, json!({"setup_completed":flag}), intent).await;
        }
        save(&client, json!({"theme":"light"}), None).await;
        assert_eq!(get(&client, PREFS).await["setup_completed"], 1);
        save(&client, json!({"setup_completed":"OFF"}), None).await;
        assert_eq!(get(&client, PREFS).await["setup_completed"], 0);
    }
    let absent = as_user(&app, 404, "owner");
    let failure = send(&absent, "POST", PREFS, r#"{"setup_completed":true}"#).await;
    assert_eq!(failure.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(failure.extensions().get::<CollectionIntent>().is_none());
}

#[tokio::test]
async fn invalid_choices_do_not_write_any_part_of_the_patch() {
    let (_dir, db) = fixture();
    let client = as_user(&routes(db), 7, "owner");
    save(&client, json!({"language":"ja","theme":"dark"}), None).await;
    let before = get(&client, PREFS).await;
    for (mut patch, detail) in [
        (
            json!({"setup_mode":"","theme":"blue"}),
            "setup_mode must be fresh, monitoring, or mixed",
        ),
        (
            json!({"theme":"auto","language":"fr"}),
            "theme must be one of: classic, dark, light, sunrise, warm",
        ),
        (
            json!({"language":"pt-br","theme":"classic"}),
            "language must be auto or one of: en, es, pt-BR, fr, de, it, nl, pl, ru, uk, tr, ar, hi, id, vi, th, fil, zh-Hans, ja, ko",
        ),
    ] {
        patch["setup_completed"] = json!(true);
        let response = send(&client, "POST", PREFS, &patch.to_string()).await;
        assert!(response.extensions().get::<CollectionIntent>().is_none());
        assert_eq!(
            payload(response, StatusCode::BAD_REQUEST).await,
            json!({"detail":detail})
        );
        assert_eq!(get(&client, PREFS).await, before);
    }
}

#[tokio::test]
async fn structural_errors_precede_choice_validation() {
    let (_dir, db) = fixture();
    let client = as_user(&routes(db), 7, "writer");
    for (body, kind) in [
        ("", "missing"),
        ("null", "model_attributes_type"),
        ("[]", "model_attributes_type"),
        ("{", "json_invalid"),
        (r#"{"setup_completed":[]}"#, "bool_type"),
        (r#"{"setup_completed":2}"#, "bool_parsing"),
    ] {
        let response = send(&client, "POST", PREFS, body).await;
        let error = payload(response, StatusCode::UNPROCESSABLE_ENTITY).await;
        assert_eq!(error["detail"][0]["type"], kind);
    }
    let response = send(
        &client,
        "POST",
        PREFS,
        r#"{"theme":4,"setup_completed":"maybe","setup_mode":"bad","selected_categories":[]}"#,
    )
    .await;
    assert_eq!(
        payload(response, StatusCode::UNPROCESSABLE_ENTITY).await,
        json!({"detail":[
            {"type":"string_type", "loc":["body","selected_categories"], "msg":"Input should be a valid string", "input":[]},
            {"type":"bool_parsing", "loc":["body","setup_completed"],
             "msg":"Input should be a valid boolean, unable to interpret input", "input":"maybe"},
            {"type":"string_type", "loc":["body","theme"], "msg":"Input should be a valid string", "input":4}
        ]})
    );
    assert_eq!(get(&client, PREFS).await, defaults());
}

#[tokio::test]
async fn methods_and_slashes_follow_the_server_routes() {
    let (_dir, db) = fixture();
    let app = as_user(&routes(db), 7, "viewer");
    for (method, path) in [("POST", MODE), ("HEAD", PREFS), ("PUT", PREFS)] {
        let response = send(&app, method, path, "").await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET");
    }
    let redirect = send(&app, "POST", "/api/preferences/?x=1", "{}").await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(redirect.headers()[header::LOCATION], "/api/preferences?x=1");
}

#[tokio::test]
async fn a_body_over_two_mebibytes_is_refused() {
    let (_dir, db) = fixture();
    let app = as_user(&routes(db), 7, "owner");
    let mut body = "{}".to_owned();
    body.push_str(&" ".repeat(2 * 1024 * 1024 - body.len()));
    assert_eq!(send(&app, "POST", PREFS, &body).await.status(), 200);
    body.push(' ');
    assert_eq!(send(&app, "POST", PREFS, &body).await.status(), 400);
}
