use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_updates_api::{
    Caller, Fixture, Intent,
    images::{Mode, Settings, Target},
    release, routes,
};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Reply {
    body: Value,
    intent: Option<Intent>,
    no_store: bool,
}

async fn call(
    app: &Router,
    role: Option<&str>,
    method: &str,
    path: &str,
    fixture: &Value,
    input: &str,
    expected: u16,
) -> Reply {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(Fixture(fixture.clone()));
    if let Some(role) = role {
        req = req.extension(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(input.to_owned())).unwrap())
        .await
        .unwrap();
    let code = response.status().as_u16();
    let no_store = response
        .headers()
        .get(header::CACHE_CONTROL)
        .is_some_and(|h| h == "no-store");
    let intent = response.extensions().get::<Intent>().cloned();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(code, expected, "{method} {path} {bytes:?}");
    if code >= 400 {
        assert!(intent.is_none());
    }
    Reply {
        body: serde_json::from_slice(&bytes).unwrap(),
        intent,
        no_store,
    }
}

const OWNER: Option<&str> = Some("owner");
const STATUS: &str = "/api/update-status";
const INFO: &str = "/api/update-info";
const UPDATE: &str = "/api/update";
const ENV: &str = "/api/env-info";
const IMAGES: &str = "/api/image-updates";
const RUN: &str = "/api/image-updates/run";

fn fleet() -> Value {
    json!({
        "release":{"current":"3.5.11", "latest":"v3.5.11"},
        "config":{"worker_a_upgrade_mode":" Managed "},
        "workers":[
            {"id":7, "client_id":"a", "status":"online", "url":"fixture",
             "system_info":r#"{"version":"  v3.5.9 ","features":["upgrade_lock"],"upgrade_lock":true}"#,
             "updates":{"worker":{"project":"demo","working_dir":"/demo","service":"app","image":"demo:3.5"},
                 "resolved":{"app":{"image":"demo:3.5.11"}},"helper":{"id":"123456789012345"}}},
            {"id":8, "status":"online", "url":"fixture", "system_info":{"device_type":"desktop"}}
        ]
    })
}

#[tokio::test]
async fn access_is_trusted_and_method_specific() {
    let app = routes();
    let f = json!({"role":"owner"});
    for (method, path) in [
        ("GET", STATUS),
        ("GET", INFO),
        ("GET", ENV),
        ("GET", IMAGES),
        ("PUT", IMAGES),
        ("POST", RUN),
        ("POST", UPDATE),
    ] {
        let got = call(&app, None, method, path, &f, "", 401).await;
        assert_eq!(got.body, json!({"detail":"Not authenticated"}));
        for (role, message) in [
            ("reader", "Read-only token"),
            ("fleet", "The fleet key only enrolls workers"),
        ] {
            let denied = call(&app, Some(role), method, path, &f, "", 403).await;
            assert_eq!(denied.body["detail"], message);
        }
        for role in ["viewer", "writer"] {
            let code = if path == STATUS { 200 } else { 403 };
            let response = call(&app, Some(role), method, path, &f, "", code).await;
            if code == 403 {
                assert_eq!(response.body["detail"], "Owner access required");
            }
        }
    }
    call(&app, OWNER, "POST", IMAGES, &f, "", 405).await;
}

#[tokio::test]
async fn series_and_security_fixes_use_different_comparisons() {
    let app = routes();
    let unknown = call(&app, OWNER, "GET", STATUS, &json!({}), "", 200).await;
    assert_eq!(
        unknown.body,
        json!({"enabled":true,"known":false,"current":"dev","latest":null,
        "behind":false,"security":false,"security_latest":null})
    );
    let mut f = json!({"release":{"current":"1.9.2","latest":"v1.9.12","security_tags":["v1.9.10","v1.9.9","v1.9.2","v2.03.0"]}});
    let status = call(&app, OWNER, "GET", STATUS, &f, "", 200).await.body;
    assert_eq!(
        status,
        json!({"enabled":true,"known":true,"current":"1.9.2","latest":"v1.9.12",
        "behind":false,"security":true,"security_latest":"v1.9.10"})
    );
    f["release"]["latest"] = json!("v1.10.0");
    assert_eq!(
        call(&app, OWNER, "GET", STATUS, &f, "", 200).await.body["behind"],
        true
    );
    assert!(!release::is_newer("1.10.0", "v1.10"));
    assert!(!release::is_newer("vv2.0", "1.0"));
    assert!(!release::is_newer("1234567890.0", "1.0"));
}

#[tokio::test]
async fn info_uses_worker_version_and_live_lock() {
    let app = routes();
    let mut f = fleet();
    let card = call(&app, OWNER, "GET", INFO, &f, "", 200).await.body;
    assert_eq!(card["current"], "v3.5.9");
    assert_eq!(card["current_display"], "v3.5.9");
    assert_eq!(card["patch_available"], true);
    assert_eq!(card["behind"], false);
    assert_eq!(card["upgrade_mode"], "managed");
    assert_eq!(card["client_id"], "a");
    assert_eq!(card["upgrade_lock"], false);
    assert_eq!(card["compose_managed"], true);
    f["workers"][0]["system_info"] = json!({"version":"3.4.²"});
    let invalid = call(&app, OWNER, "GET", INFO, &f, "", 200).await.body;
    assert_eq!(invalid["current_display"], "v3.4.²");
    for field in ["known", "behind", "patch_available"] {
        assert_eq!(invalid[field], false);
    }
    f["workers"][0]["system_info"] = json!({"version":"3.4.10"});
    let older = call(&app, OWNER, "GET", INFO, &f, "", 200).await.body;
    assert_eq!(older["behind"], true);
    assert_eq!(older["patch_available"], false);
    // Python str.strip removes U+001C..U+001F before every comparison.
    f["workers"][0]["system_info"] = json!({"version":"\u{1c}3.5.9"});
    let separated = call(&app, OWNER, "GET", INFO, &f, "", 200).await.body;
    assert_eq!(separated["current"], "3.5.9");
    assert_eq!(separated["current_display"], "v3.5.9");
    assert_eq!(separated["known"], true);
    assert_eq!(separated["patch_available"], true);
    assert!(release::is_newer("v3.5.11", "\u{1c}3.5.9"));
    f["workers"][0]["system_info"] = json!({"version":11});
    assert_eq!(
        call(&app, OWNER, "GET", INFO, &f, "", 200).await.body["current"],
        "dev"
    );
}

#[tokio::test]
async fn worker_selection_distinguishes_missing_offline_desktop_and_ambiguous() {
    let app = routes();
    let mut f = fleet();
    call(&app, OWNER, "GET", INFO, &json!({}), "", 503).await;
    for path in ["/api/update-info?worker_id=8", "/api/update?worker_id=8"] {
        let method = if path.contains("info") { "GET" } else { "POST" };
        let denied = call(&app, OWNER, method, path, &f, "", 409).await;
        let detail = denied.body["detail"].as_str().unwrap();
        assert!(detail.contains("CashPilotClub Desktop"));
        assert!(detail.contains("installer"));
        assert!(!detail.contains("updates itself"));
    }
    call(
        &app,
        OWNER,
        "GET",
        "/api/update-info?worker_id=9",
        &f,
        "",
        404,
    )
    .await;
    call(
        &app,
        Some("writer"),
        "GET",
        "/api/update-info?worker_id=bad",
        &f,
        "",
        422,
    )
    .await;
    let invalid = call(
        &app,
        OWNER,
        "POST",
        "/api/update?worker_id=bad",
        &f,
        "",
        422,
    )
    .await;
    assert_eq!(
        invalid.body["detail"][0]["loc"],
        json!(["query", "worker_id"])
    );
    f["workers"][1]["system_info"] = json!({});
    call(&app, OWNER, "GET", INFO, &f, "", 400).await;
    f["workers"][1]["status"] = json!("offline");
    let offline = call(
        &app,
        OWNER,
        "GET",
        "/api/update-info?worker_id=7&worker_id=8",
        &f,
        "",
        503,
    )
    .await;
    assert_eq!(offline.body["detail"], "Worker is offline");
    f["workers"][1]["url"] = json!("");
    let reports = call(
        &app,
        OWNER,
        "GET",
        "/api/update-info?worker_id=8",
        &f,
        "",
        503,
    )
    .await;
    assert!(
        reports.body["detail"]
            .as_str()
            .unwrap()
            .contains("only reports")
    );
}

#[tokio::test]
async fn management_is_keyed_only_by_client_id_and_worker_refusals_are_filtered() {
    let app = routes();
    let mut f = fleet();
    f["config"] = json!({"worker_7_upgrade_mode":"managed"});
    let denied = call(&app, OWNER, "POST", UPDATE, &f, "", 409).await;
    assert!(
        denied.body["detail"]
            .as_str()
            .unwrap()
            .contains("only announces")
    );
    f["config"]["worker_a_upgrade_mode"] = json!("managed");
    f["workers"][0]["updates"]["upgrade_mode"] = json!("announce");
    let locked = call(&app, OWNER, "POST", UPDATE, &f, "", 409).await;
    assert_eq!(locked.body["detail"]["error"], "self_update_unavailable");
    f["workers"][0]["updates"] = json!({"runtime_error":"synthetic outage"});
    let unavailable = call(&app, OWNER, "POST", UPDATE, &f, "", 503).await;
    assert!(!unavailable.body.to_string().contains("synthetic outage"));
    f["workers"][0]["updates"] = json!({"worker":{}});
    let refused = call(&app, OWNER, "POST", UPDATE, &f, "", 409).await;
    assert!(
        refused.body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("not managed")
    );
}

#[tokio::test]
async fn update_records_the_selected_worker_once_across_clones() {
    let app = routes();
    let f = fleet();
    let result = call(&app, OWNER, "POST", "/api/update?worker_id=7", &f, "", 200).await;
    assert_eq!(
        result.intent,
        Some(Intent::Update {
            worker_id: 7,
            timeout_seconds: 120
        })
    );
    assert_eq!(
        result.body,
        json!({"status":"updating","working_dir":"/demo","services":["app"],"updater_id":"123456789012"})
    );
    assert_eq!(
        call(&app, OWNER, "GET", INFO, &f, "", 200).await.body["updater_running"],
        true
    );
    call(&app, OWNER, "POST", UPDATE, &f, "", 409).await;
    assert_eq!(
        call(&routes(), OWNER, "GET", INFO, &f, "", 200).await.body["updater_running"],
        false
    );
}

#[tokio::test]
async fn environment_has_fixed_order_defaults_and_presence_only() {
    let f = json!({"env":{"CASHPILOT_API_KEY":true,"TZ":"Europe/Madrid","other":"ignored"}});
    let env = call(&routes(), OWNER, "GET", ENV, &f, "", 200).await.body;
    assert_eq!(env.as_array().unwrap().len(), 6);
    assert_eq!(env[0]["key"], "CASHPILOT_API_KEY");
    assert_eq!(env[0]["set_via_env"], true);
    assert_eq!(env[0]["source"], "env");
    assert_eq!(env[0]["read_only"], true);
    assert_eq!(env[1]["set_via_env"], false);
    assert_eq!(env[1]["source"], "default");
    assert_eq!(env[1]["read_only"], true);
    for i in 0..2 {
        assert!(env[i].get("value").is_none());
        assert_eq!(env[i]["is_set"], true);
    }
    assert_eq!(env[2]["value"], "cashpilot");
    assert_eq!(env[2]["source"], "default");
    assert_eq!(env[2]["read_only"], false);
    assert_eq!(env[3]["value"], "60");
    assert_eq!(env[3]["source"], "default");
    assert_eq!(env[3]["read_only"], false);
    assert_eq!(env[4]["value"], "/data");
    assert_eq!(env[4]["source"], "default");
    assert_eq!(env[4]["read_only"], true);
    assert_eq!(env[5]["value"], "Europe/Madrid");
    assert_eq!(env[5]["source"], "env");
    assert_eq!(env[5]["read_only"], true);

    let file_backed =
        json!({"env":{"CASHPILOT_API_KEY":true,"sources":{"CASHPILOT_API_KEY":"file"}}});
    let env2 = call(&routes(), OWNER, "GET", ENV, &file_backed, "", 200)
        .await
        .body;
    assert_eq!(env2[0]["source"], "file");
    assert_eq!(env2[0]["read_only"], true);
}

fn image_fixture() -> Value {
    json!({
        "config":{"image_updates": r#"{"mode":"bad","hour":true,"offer":true,"last_run":"2026-11-28","services":{"x":"bad"}}"#},
        "workers":[
            {"id":4,"name":"Zulu","status":"offline","system_info":{"features":["image_updates"]},
             "containers":[{"deployed_by":"worker","slug":"b"}]},
            {"id":1,"name":"Able","status":"online","system_info":{"features":["image_updates"]},
             "containers":[{"deployed_by":"direct","slug":"c"},{"deployed_by":"worker","service":"a"},
               {"deployed_by":"worker","slug":"a"},{"deployed_by":"external","slug":"ignored"}]},
            {"id":2,"name":"Beta","status":"online","system_info":{"device_type":"desktop","features":["image_updates"]}},
            {"id":3,"name":"Echo","system_info":{"features":"image_updates","docker_available":false}}
        ],
        "catalog":{"a":{"name":"Zulu"},"b":{"name":"Bravo"},"c":{"name":"Wrong"}},
        "custom_services":[{"slug":"c","definition":{"name":"alpha"}}]
    })
}

#[tokio::test]
async fn image_page_projects_names_capabilities_and_latest_two_hundred_rows() {
    let mut f = image_fixture();
    let log: Vec<_> = (1..=201)
        .map(|id| json!({"id":id,"worker_id":1,"slug":"c","detail":id}))
        .collect();
    f["history"] = json!(log);
    f["history"][200]["worker_id"] = json!(99);
    let result = call(&routes(), OWNER, "GET", IMAGES, &f, "", 200).await;
    assert!(result.no_store);
    let page = result.body;
    assert_eq!(page["settle_seconds"], 120);
    assert_eq!(page["workers"][0]["id"], 1);
    assert_eq!(page["workers"][1]["supported"], false);
    assert_eq!(page["workers"][2]["docker"], false);
    assert_eq!(page["workers"][2]["supported"], false);
    assert_eq!(page["workers"][3]["supported"], true);
    assert_eq!(page["workers"][3]["online"], false);
    assert_eq!(
        page["services"],
        json!([{"slug":"c","name":"alpha"},{"slug":"b","name":"Bravo"},{"slug":"a","name":"Zulu"}])
    );
    assert_eq!(page["history"].as_array().unwrap().len(), 200);
    assert_eq!(page["history"][0]["worker"], "99");
    assert_eq!(page["history"][1]["worker"], "Able");
    assert_eq!(page["history"][1]["service"], "alpha");
    assert_eq!(page["history"][199]["detail"], 2);
    assert!(page["history"][0].get("id").is_none());
    assert_eq!(
        page["settings"],
        json!({"mode":"off","hour":4,"offer":true,"last_run":"2026-11-28","workers":{},"services":{}})
    );
}

#[tokio::test]
async fn save_replaces_overrides_but_preserves_daily_stamp_and_drops_offer() {
    let app = routes();
    let f = image_fixture();
    let input = r#"{"mode":"auto","hour":"23","workers":{"1":"notify","3":null},"services":{"a":"off","c":null},"offer":true,"last_run":"ignored"}"#;
    let saved = call(&app, OWNER, "PUT", IMAGES, &f, input, 200).await.body;
    assert_eq!(
        saved,
        json!({"settings":{"mode":"auto","hour":23,"workers":{"1":"notify"},"services":{"a":"off"},"last_run":"2026-11-28"}})
    );
    let got = call(&app, OWNER, "GET", IMAGES, &json!({}), "", 200).await;
    assert_eq!(got.body["settings"], saved["settings"]);
    let run = call(&app, OWNER, "POST", RUN, &f, "", 200).await;
    assert_eq!(run.body, json!({"status":"started"}));
    assert_eq!(
        run.intent,
        Some(Intent::CheckImages(vec![Target {
            worker_id: 1,
            slug: "c".into(),
            mode: Mode::Notify
        }]))
    );
    let again = call(&app, OWNER, "POST", RUN, &f, "", 409).await;
    assert_eq!(again.body["detail"], "A check is already running.");
    let page = call(&app, OWNER, "GET", IMAGES, &f, "", 200).await.body;
    assert_eq!(page["running"], true);
    assert_eq!(page["settings"], saved["settings"]);
    call(
        &routes(),
        OWNER,
        "POST",
        RUN,
        &json!({"running":true}),
        "",
        409,
    )
    .await;
}

#[tokio::test]
async fn invalid_writes_collect_field_errors_without_mutation() {
    let app = routes();
    let f = json!({});
    let bad = call(
        &app,
        OWNER,
        "PUT",
        IMAGES,
        &f,
        r#"{"mode":"on","hour":24,"workers":{"3":"yes"},"services":null}"#,
        422,
    )
    .await;
    let errors = &bad.body["detail"];
    assert_eq!(errors[0]["type"], "literal_error");
    assert_eq!(errors[1]["type"], "less_than_equal");
    assert_eq!(errors[2]["loc"], json!(["body", "workers", "3"]));
    assert_eq!(errors[3]["type"], "dict_type");
    for input in [
        "",
        "{",
        "[]",
        "{}",
        r#"{"mode":"off","hour":-1}"#,
        r#"{"mode":"off","hour":1.1}"#,
    ] {
        call(&app, OWNER, "PUT", IMAGES, &f, input, 422).await;
    }
    let page = call(&app, OWNER, "GET", IMAGES, &f, "", 200).await.body;
    assert_eq!(
        page["settings"],
        json!({"mode":"off","hour":4,"workers":{},"services":{}})
    );
    call(
        &app,
        OWNER,
        "PUT",
        IMAGES,
        &f,
        r#"{"mode":"notify","hour":0}"#,
        200,
    )
    .await;
}

#[tokio::test]
async fn env_info_routes_matches_3x_whitespace_secrets_and_defaults() {
    use cashpilot_updates_api::{EnvLabels, env_info_routes};

    let sentinel = "super-secret-env-sentinel-98765";
    let env_map = std::collections::BTreeMap::from([
        ("CASHPILOT_API_KEY", "   "),
        ("CASHPILOT_ADMIN_API_KEY", sentinel),
        ("CASHPILOT_READONLY_API_KEY", ""),
        ("CASHPILOT_SECRET_KEY", sentinel),
        ("TZ", "Europe/Madrid"),
    ]);
    let app = env_info_routes(
        move |k| env_map.get(k).map(|v| (*v).to_owned()),
        |_| EnvLabels::default(),
    );

    // Owner GET returns exact 8 rows; whitespace CASHPILOT_API_KEY reads as unset;
    // secret plaintext never leaks.
    let mut req = Request::builder()
        .method("GET")
        .uri(ENV)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(Caller {
        uid: 1,
        role: "owner".to_owned(),
    });
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let raw_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let raw_text = String::from_utf8_lossy(&raw_bytes);
    assert!(
        !raw_text.contains(sentinel),
        "secret plaintext leaked in /api/env-info"
    );
    let rows: Value = serde_json::from_slice(&raw_bytes).unwrap();
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 8);
    assert_eq!(arr[0]["key"], "CASHPILOT_API_KEY");
    assert_eq!(arr[0]["set_via_env"], false);
    assert_eq!(arr[0]["is_set"], false);
    assert_eq!(arr[0]["read_only"], false);
    assert!(arr[0].get("value").is_none());

    assert_eq!(arr[1]["key"], "CASHPILOT_ADMIN_API_KEY");
    assert_eq!(arr[1]["set_via_env"], true);
    assert_eq!(arr[1]["is_set"], true);
    assert_eq!(arr[1]["read_only"], true);
    assert!(arr[1].get("value").is_none());

    assert_eq!(arr[2]["key"], "CASHPILOT_READONLY_API_KEY");
    assert_eq!(arr[2]["set_via_env"], false);
    assert_eq!(arr[2]["is_set"], false);
    assert_eq!(arr[2]["read_only"], true);

    assert_eq!(arr[3]["key"], "CASHPILOT_SECRET_KEY");
    assert_eq!(arr[3]["set_via_env"], true);
    assert_eq!(arr[3]["is_set"], true);
    assert_eq!(arr[3]["read_only"], true);

    assert_eq!(arr[4]["key"], "CASHPILOT_HOSTNAME_PREFIX");
    assert_eq!(arr[4]["value"], "cashpilot");
    assert_eq!(arr[4]["set_via_env"], false);
    assert_eq!(arr[4]["read_only"], false);

    assert_eq!(arr[5]["key"], "CASHPILOT_COLLECT_INTERVAL");
    assert_eq!(arr[5]["value"], "60");
    assert_eq!(arr[5]["set_via_env"], false);

    assert_eq!(arr[6]["key"], "CASHPILOT_DATA_DIR");
    assert_eq!(arr[6]["value"], "/data");
    assert_eq!(arr[6]["read_only"], true);

    assert_eq!(arr[7]["key"], "TZ");
    assert_eq!(arr[7]["value"], "Europe/Madrid");
    assert_eq!(arr[7]["set_via_env"], true);

    // Non-GET returns 405 with Allow: GET.
    let mut post_req = Request::builder()
        .method("POST")
        .uri(ENV)
        .body(Body::empty())
        .unwrap();
    post_req.extensions_mut().insert(Caller {
        uid: 1,
        role: "owner".to_owned(),
    });
    let post_resp = app.oneshot(post_req).await.unwrap();
    assert_eq!(post_resp.status(), 405);
    assert_eq!(
        post_resp
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET")
    );
}

#[tokio::test]
async fn localized_owner_guard_without_server_middleware() {
    let app = cashpilot_updates_api::env_info_routes(|_| None, |_| Default::default());
    for (role, detail) in [
        (None, "No autenticado"),
        (Some("reader"), "Token de solo lectura"),
        (
            Some("fleet"),
            "La clave de flota solo sirve para dar de alta workers",
        ),
        (Some("viewer"), "Se requiere acceso de propietario"),
    ] {
        let mut req = Request::get("/api/env-info")
            .header("accept-language", "en")
            .header("cookie", "cp-lang=es");
        if let Some(role) = role {
            req = req.extension(Caller {
                uid: 1,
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

#[test]
fn cr1_env_info_treats_ascii_separators_1c_to_1f_as_blank_for_api_key() {
    let items = cashpilot_updates_api::env_info_live(
        |key| {
            if key == "CASHPILOT_API_KEY" {
                Some("\u{001c}\u{001d}\u{001e}\u{001f}".to_owned())
            } else {
                None
            }
        },
        &cashpilot_updates_api::EnvLabels::default(),
    );
    let api_key = items
        .as_array()
        .expect("env_info_live returns array")
        .iter()
        .find(|item| item["key"] == "CASHPILOT_API_KEY")
        .expect("CASHPILOT_API_KEY row");
    assert_eq!(api_key["is_set"], json!(false));
    assert_eq!(api_key["set_via_env"], json!(false));
}

#[test]
fn the_most_specific_choice_wins() {
    let settings = Settings::parse(&json!({
        "mode": "notify",
        "workers": {"1": "off"},
        "services": {"honeygain": "auto"}
    }));
    assert_eq!(settings.effective_mode(1, "honeygain"), Mode::Auto);
    assert_eq!(settings.effective_mode(1, "grass"), Mode::Off);
    assert_eq!(settings.effective_mode(2, "grass"), Mode::Notify);

    let broken =
        Settings::parse(&json!({"mode": "auto", "hour": 99, "workers": [], "services": "x"}));
    assert_eq!(broken.hour, 4);
    assert_eq!(broken.effective_mode(1, "honeygain"), Mode::Auto);
    assert_eq!(Settings::parse(&json!("{broken")).mode, Mode::Off);
}
