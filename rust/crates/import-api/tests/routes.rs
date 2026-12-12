use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_import_api::{
    Caller, Fixture,
    custom::{image_warnings, make_slug},
    routes,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const CUSTOM: &str = "/api/custom-services";
const PREVIEW: &str = "/api/import/preview";
const APPLY: &str = "/api/import/apply";
const DRAFTS: &str = "/api/import/drafts";
const HONEY: &str = "/api/import/drafts/honeygain";
const DEPLOY: &str = "/api/import/drafts/honeygain/deploy?worker_id=7";

async fn send(
    app: &Router,
    role: &str,
    fixture: &Value,
    method: &str,
    path: &str,
    raw: String,
    status: u16,
) -> Value {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(raw))
        .unwrap();
    request.extensions_mut().insert(Fixture(fixture.clone()));
    if !role.is_empty() {
        request.extensions_mut().insert(Caller {
            uid: 7,
            role: role.into(),
        });
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let actual = response.status().as_u16();
    if actual == 200 && path.contains("/deploy") {
        assert_eq!(response.headers()["x-cashpilot-dry-run"], "true");
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(actual, status, "{role} {method} {path} {body}");
    body
}

async fn owner(
    app: &Router,
    fixture: &Value,
    method: &str,
    path: &str,
    body: Value,
    status: u16,
) -> Value {
    send(
        app,
        "owner",
        fixture,
        method,
        path,
        body.to_string(),
        status,
    )
    .await
}

fn fixture() -> Value {
    json!({
        "imported_at":"2026-01-01 08:30:00",
        "import_files":{
            "one":{"apps":{
                "honeygain":{"enabled":true,"email":"sample@example.test","password":{"is_set":true}},
                "iproyalpawns":{"enabled":true},
                "grass":{"enabled":true},
                "bitping":{"enabled":false,"email":"b@example.test","password":true},
                "unknown":{"enabled":true}
            }},
            "two":{"env":{"REPOCKET_API":{"is_set":true},"USE_PROXIES":"true","EARNAPP":"true"}},
            "three":{"env":{"_COMPOSE_PROJECT_NAME":"cashfactory","HONEYGAIN_EMAIL":"demo@example.test","HONEYGAIN_PASSWD":{"retype":true}}},
            "mixed":{"env":{"REPOCKET_API":true,"STACK_PROXY":true}}
        },
        "deployments":[{"slug":"honeygain","status":"external"},{"slug":"bitping","status":"running"}],
        "configured_keys":["bitping_email"]
    })
}

#[tokio::test]
async fn guards_precede_bad_json_and_query_validation() {
    let app = routes();
    for (method, path) in [
        ("POST", CUSTOM),
        ("PUT", "/api/custom-services/custom-x"),
        ("DELETE", "/api/custom-services/custom-x"),
        ("POST", PREVIEW),
        ("POST", APPLY),
        ("GET", DRAFTS),
        ("DELETE", HONEY),
        ("POST", "/api/import/drafts/x/deploy?worker_id=bad"),
    ] {
        for (role, status) in [
            ("", 401),
            ("viewer", 403),
            ("writer", 403),
            ("fleet", 403),
            ("reader", 403),
        ] {
            let body = send(
                &app,
                role,
                &Value::Null,
                method,
                path,
                "{broken".into(),
                status,
            )
            .await;
            assert!(body["detail"].is_string());
        }
    }
    for (role, status) in [("", 401), ("fleet", 403), ("reader", 403)] {
        send(
            &app,
            role,
            &Value::Null,
            "GET",
            CUSTOM,
            String::new(),
            status,
        )
        .await;
    }
}

#[tokio::test]
async fn preview_is_read_only_and_apply_only_remembers_names() {
    let app = routes();
    let f = fixture();
    let request = json!({"files":[{"content":"one"}],"slugs":["honeygain","bitping","honeygain"]});
    let before = owner(&app, &f, "POST", PREVIEW, request.clone(), 200).await;
    assert_eq!(before["source"], "money4band");
    assert_eq!(before["not_imported"][0]["key"], "unknown");
    let rows = &before["rows"];
    assert_eq!(rows[0]["slug"], "bitping");
    assert_eq!(rows[0]["collector"], "partly_set");
    assert_eq!(rows[0]["selected"], false);
    assert_eq!(rows[0]["existing"]["deployed"], true);
    assert_eq!(rows[1]["state"], "unusable");
    assert_eq!(rows[2]["slug"], "honeygain");
    assert_eq!(rows[2]["collector"], "will_set");
    assert_eq!(rows[2]["existing"], json!({"deployed":false,"draft":false}));
    assert!(rows[2].get("env").is_none());
    assert_eq!(rows[2]["fields"][0]["value"], "sample@example.test");
    assert!(rows[2]["fields"][1].get("value").is_none());
    assert_eq!(rows[3]["state"], "not_deployable");
    assert_eq!(rows[3]["fields"], json!([]));
    assert_eq!(
        owner(&app, &f, "GET", DRAFTS, Value::Null, 200).await,
        json!([])
    );

    assert_eq!(
        owner(&app, &f, "POST", APPLY, request.clone(), 200).await,
        json!({"saved":["honeygain","bitping"],"collectors_set":["honeygain"]})
    );
    let after = owner(&app, &f, "POST", PREVIEW, request.clone(), 200).await;
    assert_eq!(after["rows"][2]["collector"], "already_set");
    assert_eq!(after["rows"][2]["existing"]["draft"], true);
    assert_eq!(
        owner(&app, &f, "POST", APPLY, request, 200).await["collectors_set"],
        json!([])
    );
    let drafts = owner(&app, &f, "GET", DRAFTS, Value::Null, 200).await;
    assert_eq!(
        drafts[1],
        json!({"slug":"honeygain","name":"Honeygain","source":"money4band","imported_at":"2026-01-01 08:30:00","keys":["HONEYGAIN_EMAIL","HONEYGAIN_PASSWORD"]})
    );
    assert!(!drafts.to_string().contains("example.test"));
    assert_eq!(
        owner(&routes(), &f, "GET", DRAFTS, Value::Null, 200).await,
        json!([])
    );
    send(&app, "owner", &f, "POST", DEPLOY, String::new(), 501).await;
    assert_eq!(
        owner(&app, &f, "DELETE", HONEY, Value::Null, 200).await,
        json!({"status":"forgotten"})
    );
    owner(&app, &f, "DELETE", HONEY, Value::Null, 404).await;
    owner(&app, &f, "POST", DEPLOY, Value::Null, 404).await;
}

#[tokio::test]
async fn validation_inputs_exclude_custom_settings_and_unrelated_query_parameters() {
    let app = routes();
    let f = Value::Null;
    let expected = json!({"detail":[
        {"loc":["body","name"],"type":"missing","msg":"Field required","input":{}},
        {"loc":["body","image"],"type":"missing","msg":"Field required","input":{}}
    ]});
    for body in [
        json!({}),
        json!({"env":[{"key":"DEMO","secret":true,"value":"marker"}],"command":"marker","other":"marker"}),
    ] {
        assert_eq!(owner(&app, &f, "POST", CUSTOM, body, 422).await, expected);
    }
    let path = "/api/import/drafts/absent/deploy?worker_id=%20bad%20&other=marker";
    let response = send(&app, "owner", &f, "POST", path, String::new(), 422).await;
    assert_eq!(
        response,
        json!({"detail":[{
            "loc":["query","worker_id"],"type":"int_parsing","input":" bad ",
            "msg":"Input should be a valid integer, unable to parse string as an integer"
        }]})
    );
}

#[tokio::test]
async fn file_errors_preserve_catalog_text_and_never_decode_settings() {
    let app = routes();
    let f = Value::Null;
    for (content, expected) in [
        ("\u{feff}  {invalid marker", "demo is not valid JSON."),
        ("{} marker", "demo is not valid JSON."),
        (
            r#"{"apps":{}}"#,
            "Could not tell which tool wrote these files. Pick the tool you used.",
        ),
        (
            " M4B_ENCRYPTED:marker",
            concat!(
                "demo is an encrypted money4band 5.0 file. In your money4band folder, run ",
                "`config edit` with the release file for your system (for example ",
                "`./Money4Band-linux-amd64 config edit`), or `python run.py config edit` from source. ",
                "Copy the decrypted JSON it opens, and paste it here."
            ),
        ),
    ] {
        let body = json!({"files":[{"name":"de\nmo","content":content}], "slugs":["demo"]});
        for path in [PREVIEW, APPLY] {
            let error = owner(&app, &f, "POST", path, body.clone(), 400).await;
            assert_eq!(error, json!({"detail":expected}));
        }
    }
    let body = json!({"files":[{"content":"{"},{"content":"marker\0"}]});
    let error = owner(&app, &f, "POST", PREVIEW, body, 400).await;
    assert_eq!(error, json!({"detail":"file 2 is not a text file."}));
}

#[tokio::test]
async fn first_notice_is_the_catalog_stop_text_for_the_selected_tool() {
    let app = routes();
    let f = fixture();
    for (id, tool, stop) in [
        (
            "one",
            "money4band",
            "Stop money4band first: choose 'Stop apps stack' in its menu, or run `docker compose down` in its folder.",
        ),
        (
            "two",
            "internetincome",
            "Stop InternetIncome first: run `sudo bash internetIncome.sh --delete` in its folder.",
        ),
        (
            "three",
            "cashfactory",
            "Stop CashFactory first: run `docker compose down` in its folder, then remove its Portainer and Watchtower containers, which hold the Docker socket.",
        ),
    ] {
        for source in ["auto", tool] {
            let body = json!({"source":source,"files":[{"content":id}]});
            let preview = owner(&app, &f, "POST", PREVIEW, body, 200).await;
            assert_eq!(preview["source"], tool);
            assert_eq!(preview["notices"][0], stop);
        }
    }
}

#[tokio::test]
async fn file_and_body_limits_never_reflect_the_upload() {
    let app = routes();
    let f = fixture();
    for raw in ["bad-input".to_owned(), "[]".into(), "{".into()] {
        let result = send(&app, "owner", &f, "POST", PREVIEW, raw, 400).await;
        assert_eq!(result, json!({"detail":"Expected a JSON object."}));
    }
    send(
        &app,
        "owner",
        &f,
        "POST",
        APPLY,
        "a".repeat(256 * 1024 + 1),
        413,
    )
    .await;
    for (body, status) in [
        (json!({"files":[{"content":"a".repeat(65537)}]}), 413),
        (json!({"files":[{"content":"a".repeat(8193)}]}), 400),
        (json!({"files":[{"content":"\n".repeat(5001)}]}), 400),
        (json!({"files":[{"content":"marker\0"}]}), 400),
        (json!({"files":[{"content":"M4B_ENCRYPTED:marker"}]}), 400),
        (json!({"files":[{"content":"marker"}]}), 400),
        (
            json!({"files":[{"content":"one"},{"content":"three"}]}),
            400,
        ),
        (json!({"files":[{"content":"mixed"}]}), 400),
        (
            json!({"files":[{"content":"one"}],"source":"internetincome"}),
            400,
        ),
        (json!({"files":[{"content":"one"}],"source":"unknown"}), 400),
        (json!({"files":[1,2,3,4,5]}), 400),
        (json!({"files":[{}]}), 400),
        (json!({}), 400),
    ] {
        let result = owner(&app, &f, "POST", PREVIEW, body, status).await;
        assert!(!result.to_string().contains("marker"));
    }
}

#[tokio::test]
async fn validate_all_choices_before_saving_and_report_partial_storage_errors() {
    let app = routes();
    let mut f = fixture();
    for choice in [
        json!([]),
        json!([1]),
        json!(["honeygain", "unknown"]),
        json!(["honeygain", "grass"]),
        json!(["iproyal"]),
    ] {
        owner(
            &app,
            &f,
            "POST",
            APPLY,
            json!({"files":[{"content":"one"}],"slugs":choice}),
            400,
        )
        .await;
    }
    let mut body = json!({"files":[{"content":"one"}],"slugs":["honeygain","bitping"]});
    for invalid in [json!([]), json!({"honeygain":false})] {
        body["extra"] = invalid;
        owner(&app, &f, "POST", APPLY, body.clone(), 400).await;
    }
    body["extra"] = Value::Null;
    f["ephemeral_key"] = true.into();
    owner(&app, &f, "POST", APPLY, body.clone(), 409).await;
    assert_eq!(
        owner(&app, &f, "GET", DRAFTS, Value::Null, 200).await,
        json!([])
    );
    f["ephemeral_key"] = false.into();
    f["fail_save"] = "bitping".into();
    let failure = owner(&app, &f, "POST", APPLY, body, 500).await;
    assert_eq!(
        failure["detail"],
        "Saving Bitping failed. 1 service is already saved: honeygain."
    );
    let drafts = owner(&app, &f, "GET", DRAFTS, Value::Null, 200).await;
    assert_eq!(drafts.as_array().unwrap().len(), 1);
    assert_eq!(drafts[0]["slug"], "honeygain");
}

#[tokio::test]
async fn only_apply_uses_extra_and_catalog_patterns() {
    let app = routes();
    let f = fixture();
    let mut body = json!({"files":[{"content":"two"}],"slugs":["repocket"]});
    owner(&app, &f, "POST", APPLY, body.clone(), 400).await;
    body["extra"] = json!({"repocket":{"RP_EMAIL":"sample@example.test"}});
    let preview = owner(&app, &f, "POST", PREVIEW, body.clone(), 200).await;
    assert_eq!(preview["source"], "internetincome");
    assert_eq!(preview["rows"][1]["state"], "missing_fields");
    assert_eq!(preview["notices"].as_array().unwrap().len(), 2);
    owner(&app, &f, "POST", APPLY, body.clone(), 200).await;
    body["slugs"] = json!(["earnapp"]);
    body["extra"] = json!({"earnapp":{"EARNAPP_UUID":"invalid"}});
    owner(&app, &f, "POST", APPLY, body, 400).await;
    let preview = owner(
        &app,
        &f,
        "POST",
        PREVIEW,
        json!({"files":[{"content":"three"}]}),
        200,
    )
    .await;
    assert_eq!(preview["source_name"], "CashFactory");
    assert_eq!(preview["rows"][0]["fields"][1]["state"], "retype");
}

#[tokio::test]
async fn seeded_drafts_are_filtered_and_preflight_cannot_deploy() {
    let app = routes();
    let f = json!({"import_drafts":[{"slug":"honeygain","source":"money4band","keys":["HONEYGAIN_EMAIL"],"other":"discard"},{"slug":"iproyal"}]});
    let response = owner(&app, &f, "POST", DEPLOY, json!({}), 400).await;
    assert_eq!(response["detail"], "Missing required fields: Password");
    owner(
        &app,
        &f,
        "POST",
        DEPLOY,
        json!({"expected_containers":[1]}),
        422,
    )
    .await;
    owner(
        &app,
        &f,
        "POST",
        "/api/import/drafts/iproyal/deploy",
        json!({}),
        410,
    )
    .await;
    owner(
        &app,
        &f,
        "POST",
        "/api/import/drafts/honeygain/deploy?worker_id=x",
        json!({}),
        422,
    )
    .await;
    assert!(
        !owner(&app, &f, "GET", DRAFTS, Value::Null, 200)
            .await
            .to_string()
            .contains("discard")
    );
    owner(&app, &f, "DELETE", HONEY, Value::Null, 200).await;
    owner(&app, &f, "POST", DEPLOY, json!({}), 404).await;
}

#[tokio::test]
async fn owner_display_and_role_redaction_survive_edits_and_deletes() {
    let app = routes();
    let f = Value::Null;
    let mut payload = json!({"name":"Demo 2","image":"example.test:5000/demo","command":"demo flag","data_path":"/data",
        "env":[{"key":"COLOR","value":"teal"},{"key":"FLAG","secret":true,"is_set":true}],"ports":[1]});
    let created = owner(&app, &f, "POST", CUSTOM, payload.clone(), 200).await;
    assert_eq!(created["slug"], "custom-demo2");
    assert_eq!(created["warnings"].as_array().unwrap().len(), 1);
    let path = "/api/custom-services/custom-demo2";
    let all = owner(&app, &f, "GET", CUSTOM, Value::Null, 200).await;
    assert_eq!(all[0]["definition"]["env"][0]["value"], "teal");
    assert_eq!(
        all[0]["definition"]["env"][1],
        json!({"key":"FLAG","value":"","secret":true,"is_set":true})
    );
    assert_eq!(
        all[0]["docker"],
        json!({"image":"example.test:5000/demo","command":"demo flag","volumes":["cashpilot-custom-demo2-data:/data"],"resources":{"mem_limit":"512m"},"env":[]})
    );
    for role in ["viewer", "writer"] {
        let view = send(&app, role, &f, "GET", CUSTOM, String::new(), 200).await;
        assert_eq!(view[0]["definition"]["command_set"], true);
        assert!(view[0]["docker"].get("command").is_none());
        assert!(!view.to_string().contains("teal"));
        assert!(!view.to_string().contains("demo flag"));
    }
    payload["name"] = "Changed".into();
    payload["image"] = "demo:1".into();
    payload["env"][1] = json!({"key":"FLAG","secret":true,"value":""});
    assert_eq!(
        owner(&app, &f, "PUT", path, payload.clone(), 200).await,
        json!({"warnings":[],"deployed":false})
    );
    let edited = owner(&app, &f, "GET", CUSTOM, Value::Null, 200).await;
    assert_eq!(edited[0]["definition"]["env"][1]["is_set"], true);
    assert_eq!(edited[0]["slug"], "custom-demo2");
    owner(&app, &f, "DELETE", path, Value::Null, 200).await;
    owner(&app, &f, "DELETE", path, Value::Null, 404).await;
    payload["name"] = "Demo 2".into();
    assert_eq!(
        owner(&app, &f, "POST", CUSTOM, payload, 200).await["slug"],
        "custom-demo2-v2"
    );
}

#[tokio::test]
async fn custom_validation_and_deployment_conflicts() {
    let app = routes();
    let mut f = json!({"custom_services":{"custom-x":{"name":"X","image":"x:1"}},
        "placements":[{"slug":"custom-x","worker_id":2}],
        "worker_specs":[{"slug":"custom-x","worker_id":2,"spec":{"instances":2}}],
        "containers":[{"slug":"custom-x","_node":"Alpha"}]});
    let path = "/api/custom-services/custom-x";
    let payload = json!({"name":"Example","image":"demo:2","data_path":"/app/data"});
    for (key, v) in [
        ("image", json!("https://example.test")),
        ("name", json!("")),
        ("mem_limit", json!("17g")),
        ("data_path", json!("/a/../b")),
        ("command", json!("a\nb")),
        ("env", json!([{"key":"nvidia_mode"}])),
        ("env", json!([{"key":"A"},{"key":"A"}])),
        ("env", json!([{"key":"9bad"}])),
        ("env", json!([{"key":"A","value":"x".repeat(4097)}])),
    ] {
        let mut invalid = payload.clone();
        invalid[key] = v;
        owner(&app, &f, "POST", CUSTOM, invalid, 400).await;
    }
    owner(&app, &f, "POST", CUSTOM, json!({"env":"wrong"}), 422).await;
    owner(
        &app,
        &f,
        "PUT",
        "/api/custom-services/honeygain",
        payload.clone(),
        404,
    )
    .await;
    owner(&app, &f, "PUT", path, payload.clone(), 409).await;
    let refusal = owner(&app, &f, "DELETE", path, Value::Null, 409).await;
    assert_eq!(
        refusal["detail"],
        "custom-x is still deployed on Alpha, worker 2. Remove it from every box first."
    );
    f["worker_specs"][0]["spec"]["instances"] = 1.into();
    assert_eq!(
        owner(&app, &f, "PUT", path, payload, 200).await["deployed"],
        true
    );
    let busy = json!({"custom_deploying":["custom-x"]});
    owner(&app, &busy, "DELETE", path, Value::Null, 409).await;
    owner(&app, &Value::Null, "DELETE", path, Value::Null, 200).await;
    assert_eq!(
        owner(&app, &f, "GET", CUSTOM, Value::Null, 200).await,
        json!([])
    );
}

#[test]
fn reserved_suffixes_and_pinning() {
    for (name, slug) in [
        ("Next", "custom-servicenext"),
        ("Demo Moving", "custom-demomoving"),
        ("2", "custom-service2"),
        ("!", "custom-service"),
    ] {
        assert_eq!(make_slug(name, |_| false), slug);
    }
    assert!(image_warnings("registry.test:8080/demo:3").is_empty());
    assert!(image_warnings(&format!("demo:latest@sha256:{}", "a".repeat(64))).is_empty());
}

#[tokio::test]
async fn deploy_projection_requires_a_matching_synthetic_target_and_preserves_draft() {
    let app = routes();
    let mut f = json!({
        "import_drafts":[{"slug":"honeygain","keys":["HONEYGAIN_EMAIL","HONEYGAIN_PASSWORD"]}],
        "deploy_observations":[{"slug":"honeygain","worker_id":7,"container_id":"synthetic","other":"excluded"}]
    });
    let path = "/api/import/drafts/honeygain/deploy";
    owner(&app, &f, "POST", path, Value::Null, 503).await;
    f["workers"] = json!([{"id":7,"status":"online","can_command":true},{"id":8,"status":"online","can_command":true}]);
    owner(&app, &f, "POST", path, Value::Null, 400).await;
    owner(
        &app,
        &f,
        "POST",
        "/api/import/drafts/honeygain/deploy?worker_id=8",
        Value::Null,
        501,
    )
    .await;
    f["workers"][1]["desktop"] = true.into();
    for target in [path, DEPLOY] {
        assert_eq!(
            owner(&app, &f, "POST", target, Value::Null, 200).await,
            json!({"status":"deployed","container_id":"synthetic"})
        );
    }
    assert_eq!(
        owner(&app, &f, "GET", DRAFTS, Value::Null, 200).await[0]["slug"],
        "honeygain"
    );
}
