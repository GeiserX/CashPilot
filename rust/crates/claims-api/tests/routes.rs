use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_claims_api::{Caller, Fixture, Intents, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn scenario() -> Value {
    serde_json::from_str(include_str!("scenario.json")).unwrap()
}
fn fixture() -> Value {
    scenario()["fixture"].take()
}

async fn send(
    app: &Router,
    f: &Value,
    role: &str,
    method: &str,
    path: &str,
    body: Value,
    expected: u16,
) -> (Value, Intents) {
    let data = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    send_raw(app, f, role, method, path, data, expected).await
}

async fn send_raw(
    app: &Router,
    f: &Value,
    role: &str,
    method: &str,
    path: &str,
    data: Body,
    expected: u16,
) -> (Value, Intents) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json")
        .extension(Fixture(f.clone()));
    if !role.is_empty() {
        req = req.extension(Caller {
            uid: 4,
            role: role.into(),
        })
    }
    let response = app.clone().oneshot(req.body(data).unwrap()).await.unwrap();
    let intents = response
        .extensions()
        .get::<Intents>()
        .cloned()
        .unwrap_or_default();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(status, expected, "{method} {path} {bytes:?}");
    (serde_json::from_slice(&bytes).unwrap(), intents)
}

#[tokio::test]
async fn pinned_handler_sequence() {
    compare_handlers(false).await;
}

#[tokio::test]
#[should_panic(expected = "step 0 response changed")]
async fn rejects_a_changed_claim_response() {
    compare_handlers(true).await;
}

async fn compare_handlers(change_first_response: bool) {
    let app = routes();
    let case = scenario();
    let rows: Vec<Value> = serde_json::from_str(include_str!("responses.json")).unwrap();
    let steps = case["requests"].as_array().unwrap();
    assert_eq!(steps.len(), 17);
    assert_eq!(rows.len(), steps.len());
    for (n, step) in steps.iter().enumerate() {
        let status = step[4].as_u64().unwrap() as u16;
        let (body, _) = send(
            &app,
            &case["fixture"],
            step[0].as_str().unwrap(),
            step[1].as_str().unwrap(),
            step[2].as_str().unwrap(),
            step[3].clone(),
            status,
        )
        .await;
        assert_eq!(
            body.pointer(step[5].as_str().unwrap()),
            Some(&step[6]),
            "step {n} {body}"
        );
        let mut response = json!([status, body]);
        if change_first_response && n == 0 {
            response[1]["evaluated_at"] = Value::Null;
        }
        assert_eq!(response, rows[n], "step {n} response changed");
    }
}

#[tokio::test]
async fn gates_validation_and_unavailable() {
    let app = routes();
    let f = fixture();
    for (role, m, path, body, code, detail) in [
        (
            "",
            "GET",
            "/api/claims",
            Value::Null,
            401,
            "Not authenticated",
        ),
        (
            "fleet",
            "GET",
            "/api/obligations",
            Value::Null,
            403,
            "The fleet key only enrolls workers",
        ),
        (
            "reader",
            "POST",
            "/api/claims/open/claim",
            Value::Null,
            403,
            "Read-only token",
        ),
        (
            "writer",
            "POST",
            "/api/claims/pool/check",
            Value::Null,
            403,
            "Owner access required",
        ),
        (
            "owner",
            "POST",
            "/api/claims/bad/mark",
            json!({"result":"oops"}),
            400,
            "Mark it as claimed or skipped.",
        ),
        (
            "owner",
            "GET",
            "/api/claims/bad/log",
            Value::Null,
            404,
            "This service has no daily reward in use here.",
        ),
        (
            "owner",
            "POST",
            "/api/obligations/open/bad",
            json!({"action":"mute"}),
            404,
            "No such reminder",
        ),
        (
            "owner",
            "POST",
            "/api/obligations/open/bad",
            json!({"action":"bad"}),
            400,
            "action must be one of done, snooze, mute, unmute",
        ),
    ] {
        let (v, intents) = send(&app, &f, role, m, path, body, code).await;
        assert_eq!(v, json!({"detail":detail}));
        assert!(intents.operations.is_empty() && intents.audits.is_empty());
    }
    let (v, _) = send(
        &app,
        &f,
        "owner",
        "PUT",
        "/api/claims/pool/auto",
        json!({"enabled":1}),
        422,
    )
    .await;
    assert_eq!(
        v,
        json!({"detail":[{"type":"bool_type","loc":["body","enabled"],"msg":"Input should be a valid boolean","input":1}]})
    );
    let (v, _) = send(
        &app,
        &f,
        "reader",
        "GET",
        "/api/claims/pool/log?limit=x",
        Value::Null,
        422,
    )
    .await;
    assert_eq!(v["detail"][0]["type"], "int_parsing");
    for path in ["/api/obligations", "/api/claims"] {
        let (v, _) = send(
            &app,
            &json!({"unavailable":true}),
            "reader",
            "GET",
            path,
            Value::Null,
            503,
        )
        .await;
        assert_eq!(v, json!({"detail":"Could not check"}));
    }
}

#[tokio::test]
async fn log_limit_is_validated_before_caller_and_service_lookup() {
    let app = routes();
    let f = fixture();
    for role in ["", "fleet"] {
        let (v, intents) = send(
            &app,
            &f,
            role,
            "GET",
            "/api/claims/missing/log?limit=bad",
            Value::Null,
            422,
        )
        .await;
        assert_eq!(
            v,
            json!({"detail":[{
                "type":"int_parsing", "loc":["query","limit"], "input":"bad",
                "msg":"Input should be a valid integer, unable to parse string as an integer"
            }]})
        );
        assert!(intents.operations.is_empty() && intents.audits.is_empty());
    }
    for (role, status) in [("", 401), ("fleet", 403)] {
        send(
            &app,
            &f,
            role,
            "GET",
            "/api/claims/missing/log?limit=bad&limit=2",
            Value::Null,
            status,
        )
        .await;
    }
}

#[tokio::test]
async fn mark_body_validation_precedes_authentication() {
    let app = routes();
    let f = fixture();
    let mark = "/api/claims/missing/mark";
    let (v, _) = send(&app, &f, "", "POST", mark, json!({}), 422).await;
    assert_eq!(v["detail"][0]["loc"], json!(["body", "result"]));
    send(&app, &f, "", "POST", mark, json!({"result":"claimed"}), 401).await;
}

#[tokio::test]
async fn malformed_json_uses_decoder_reasons_and_character_offsets() {
    let app = routes();
    let f = fixture();
    let key = "Expecting property name enclosed in double quotes";
    for (raw, offset, reason) in [
        ("{", 1, key),
        ("{\n  x", 4, key),
        ("{\"é\": {\n ", 9, key),
        (r#"{"result":}"#, 10, "Expecting value"),
        (r#"{"result""#, 9, "Expecting ':' delimiter"),
        (r#"{"result" 1}"#, 10, "Expecting ':' delimiter"),
        (
            r#"{"result":"unfinished"#,
            10,
            "Unterminated string starting at",
        ),
        (r#"{"result":1"#, 11, "Expecting ',' delimiter"),
        ("{} {}", 3, "Extra data"),
    ] {
        let (v, intents) = send_raw(
            &app,
            &f,
            "owner",
            "POST",
            "/api/claims/missing/mark",
            Body::from(raw),
            422,
        )
        .await;
        assert_eq!(
            v,
            json!({"detail":[{
                "type":"json_invalid", "loc":["body",offset], "msg":"JSON decode error",
                "input":{}, "ctx":{"error":reason}
            }]}),
            "{raw:?}"
        );
        assert!(intents.operations.is_empty() && intents.audits.is_empty());
    }
}

#[tokio::test]
async fn cooldown_pause_resume_and_provider_hold() {
    let mut f = fixture();
    let app = routes();
    let check = "/api/claims/pool/check";
    let claim = "/api/claims/pool/claim";
    let auto = "/api/claims/pool/auto";
    let resume = "/api/claims/pool/resume";
    for expected in [1, 0] {
        let (_, meta) = send(&app, &f, "owner", "PUT", auto, json!({"enabled":true}), 200).await;
        assert_eq!(meta.audits.len(), expected);
        let (v, meta) = send(&app, &f, "owner", "POST", check, Value::Null, 200).await;
        assert_eq!(v["amount"], 3.5);
        assert_eq!(meta.operations.len(), expected);
    }
    f["observations"]["pool"]["claim"] =
        json!({"result":"captcha","retry_after":900,"detail":" test@example.invalid "});
    let (v, meta) = send(&app, &f, "owner", "POST", claim, Value::Null, 200).await;
    assert_eq!(v["result"], "captcha");
    assert!(v["amount"].is_null());
    assert_eq!(meta.operations[0]["action"], "claim");
    send(&app, &f, "owner", "POST", check, Value::Null, 409).await;
    let (v, meta) = send(&app, &f, "owner", "POST", resume, Value::Null, 200).await;
    assert!(v["auto"]["paused"].is_null());
    assert_eq!(v["auto"]["next_attempt_at"], "2026-12-01T00:45:00+00:00");
    assert_eq!(meta.audits[0]["result"], "captcha");
    let (_, meta) = send(&app, &f, "owner", "POST", claim, Value::Null, 409).await;
    assert!(meta.operations.is_empty());
    let (v, _) = send(
        &app,
        &f,
        "reader",
        "GET",
        "/api/claims/pool/log?limit=0",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(
        v["entries"],
        json!([{"at":f["now"],"trigger":"manual","result":"captcha","detail":"…@…","amount":null,"currency":null}])
    );
    f["now"] = json!("2026-12-01T00:45:00Z");
    f["observations"]["pool"]["status"] = json!({"status":"awarded","amount":"2.5"});
    let (v, meta) = send(&app, &f, "owner", "POST", check, Value::Null, 200).await;
    assert_eq!(meta.operations.len(), 1);
    assert_eq!(v["amount"], 2.5);
}

#[tokio::test]
async fn account_switch_lapses_once_and_does_not_reuse_marks_or_status() {
    let mut f = fixture();
    let app = routes();
    send(
        &app,
        &f,
        "owner",
        "PUT",
        "/api/claims/pool/auto",
        json!({"enabled":true}),
        200,
    )
    .await;
    send(
        &app,
        &f,
        "owner",
        "POST",
        "/api/claims/pool/claim",
        Value::Null,
        200,
    )
    .await;
    f["observations"]["pool"]["account"] = json!(8);
    for expected in [1, 0] {
        let (v, meta) = send(&app, &f, "reader", "GET", "/api/claims", Value::Null, 200).await;
        assert_eq!(v["items"][1]["state"], "unknown");
        assert_eq!(v["items"][1]["auto"]["enabled"], false);
        assert_eq!(meta.audits.len(), expected);
    }
    let (v, _) = send(
        &app,
        &f,
        "reader",
        "GET",
        "/api/claims/pool/log?limit=10&limit=1",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(v["entries"].as_array().unwrap().len(), 1);
    assert_eq!(v["entries"][0]["detail"], "login_changed");
    assert!(v["entries"][0].get("account").is_none());
    f["observations"]["pool"]["claim"] = Value::Null;
    let (_, meta) = send(
        &app,
        &f,
        "owner",
        "POST",
        "/api/claims/pool/claim",
        Value::Null,
        409,
    )
    .await;
    assert_eq!(meta.operations.len(), 1);
    assert!(meta.audits.is_empty());
}

#[tokio::test]
async fn overlap_claim_closes_only_the_latest_utc_occurrence() {
    let mut f = fixture();
    let app = routes();
    send(
        &app,
        &f,
        "owner",
        "POST",
        "/api/claims/pool/claim",
        Value::Null,
        200,
    )
    .await;
    f["local_now"] = f["now"].clone();
    let (v, _) = send(
        &app,
        &f,
        "reader",
        "GET",
        "/api/obligations",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["occurrence"], "2026-11-01");
    let (_, meta) = send(
        &app,
        &f,
        "writer",
        "POST",
        "/api/obligations/pool/pool",
        json!({"action":"done"}),
        200,
    )
    .await;
    assert_eq!(meta.audits[0]["detail"], "2026-11-01");
    let (v, _) = send(
        &app,
        &f,
        "reader",
        "GET",
        "/api/obligations",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(v["items"], json!([]));
    let (v, _) = send(
        &routes(),
        &f,
        "reader",
        "GET",
        "/api/obligations",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn owner_only_expiry_mute_and_clipped_snooze() {
    let app = routes();
    let mut f = fixture();
    f["facts"] = json!({"open":{"credentials":[{"field":"sample","status":"expiring_soon","due":"2026-12-02","occurrence":"v1"}]}});
    let endpoint = "/api/obligations/open/credential%3Asample";
    for (role, action, status) in [
        ("writer", "mute", 404),
        ("owner", "done", 400),
        ("owner", "mute", 200),
    ] {
        send(
            &app,
            &f,
            role,
            "POST",
            endpoint,
            json!({"action":action}),
            status,
        )
        .await;
    }
    for (role, count) in [("reader", 0), ("owner", 1)] {
        let (v, _) = send(&app, &f, role, "GET", "/api/obligations", Value::Null, 200).await;
        assert_eq!(v["muted"].as_array().unwrap().len(), count);
    }
    send(
        &app,
        &f,
        "owner",
        "POST",
        endpoint,
        json!({"action":"unmute"}),
        200,
    )
    .await;
    let (v, _) = send(
        &app,
        &f,
        "owner",
        "POST",
        endpoint,
        json!({"action":"snooze","days":"7"}),
        200,
    )
    .await;
    assert_eq!(v["snoozed_until"], "2026-12-07");
    f["local_now"] = json!("2026-12-02T10:00:00-05:00");
    for (role, visible) in [("writer", false), ("owner", true)] {
        let (v, _) = send(&app, &f, role, "GET", "/api/obligations", Value::Null, 200).await;
        assert_eq!(
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "credential" && i["can_snooze"] == false),
            visible
        );
    }
}
