use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_deployment_api::{
    Caller, Fixture, catalog_fingerprint, device_hostname, parse_verdict, routes,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const DEPLOY: &str = "/api/deploy/honeygain";
const NAMES: &str = "/api/deploy/honeygain/device-names";
const COPIES: &str = "/api/deploy/honeygain/device-names/copies";
const IGNORE: &str = "/api/services/honeygain/drift/ignore?worker_id=7";
const PREFLIGHT: &str = "/api/services/honeygain/preflight";
const DISCLOSURE: &str = "/api/services/honeygain/disclosure";
const RISK: &str = "/api/services/honeygain/deploy-risk";
const COVERAGE: &str = "/api/disclosure/coverage";

async fn call(
    app: &Router,
    path: &str,
    role: &str,
    f: &Value,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let post = path.starts_with("/api/deploy/") || path.contains("/drift/ignore");
    let mut req = if post {
        Request::post(path)
    } else {
        Request::get(path)
    };
    if !role.is_empty() {
        req = req.extension(Caller {
            uid: 17,
            role: role.to_owned(),
        })
    }
    let bytes = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let req = req
        .extension(Fixture(f.clone()))
        .header("content-type", "application/json")
        .body(bytes)
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    if post && status.is_success() {
        assert_eq!(response.headers()["x-cashpilot-dry-run"], "true")
    }
    let data = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(status.as_u16(), expected, "{path} {value}");
    value
}
fn fixture() -> Value {
    json!({
        "workers":[{"id":7,"name":"Lab","client_id":"node-a","status":"online","url":"invented",
            "system_info":{"egress_ip":"exit-home","arch":"amd64","docker_available":true,"features":["proxy_tunnel","proxied_if_running"]},
            "observations":{"honeygain":{"container_id":"demo-copy"}}}],
        "deployments":[{"slug":"honeygain","worker_id":7,"spec":{"env":{"HONEYGAIN_DEVICE_NAME":"cashpilot-cashpilot"},"present":["HONEYGAIN_EMAIL","HONEYGAIN_PASSWORD"]}}]
    })
}

#[tokio::test]
async fn role_checks_cover_all_routes() {
    let app = routes();
    let f = json!({"role":"owner"});
    for path in [
        DEPLOY, NAMES, COPIES, IGNORE, PREFLIGHT, DISCLOSURE, RISK, COVERAGE,
    ] {
        for (role, status) in [("", 401), ("reader", 403), ("fleet", 403)] {
            let body = call(&app, path, role, &f, None, status).await;
            assert!(body["detail"].is_string());
        }
    }
    for path in [DEPLOY, NAMES, COPIES, IGNORE] {
        let body = call(&app, path, "writer", &f, None, 403).await;
        assert_eq!(body["detail"], "Owner access required");
    }
}

#[tokio::test]
async fn disclosure_risk_and_coverage_distinguish_partial_evidence() {
    let app = routes();
    let f = json!({});
    let d = call(&app, DISCLOSURE, "viewer", &f, None, 200).await;
    assert_eq!(d["routes_third_party_traffic"], true);
    assert_eq!(d["answered_count"], 5);
    assert_eq!(d["critical_unanswered"], false);
    let coverage = call(&app, COVERAGE, "writer", &f, None, 200).await;
    let missing = coverage["undocumented_slugs"].as_array().unwrap();
    assert!(!missing.is_empty());
    assert!(missing.windows(2).all(|p| p[0].as_str() < p[1].as_str()));
    assert_eq!(
        coverage["undocumented"].as_u64().unwrap(),
        missing.len() as u64
    );
    let path = format!("/api/services/{}/deploy-risk", missing[0].as_str().unwrap());
    let unknown = call(&app, &path, "writer", &f, None, 200).await;
    assert_eq!(unknown["attribution"]["documented"], false);
    let risk = call(&app, RISK, "writer", &f, None, 200).await;
    assert_eq!(risk["attribution"]["documented"], true);
    assert_eq!(risk["isolation"]["verdict"], "isolatable");
    let storage = call(
        &app,
        "/api/services/storj/deploy-risk",
        "writer",
        &f,
        None,
        200,
    )
    .await;
    assert!(storage["attribution"].is_null());
    assert_eq!(
        storage["isolation"]["exceptions"][3]["kind"],
        "collector_reachability"
    );
    let miner = call(
        &app,
        "/api/services/xmrig/deploy-risk",
        "writer",
        &f,
        None,
        200,
    )
    .await;
    assert!(miner["mining"]["dev_fee_percent"].is_number());
    call(
        &app,
        "/api/services/no-such-slug/disclosure",
        "owner",
        &f,
        None,
        404,
    )
    .await;
}

#[test]
fn ambiguous_prose_and_catalog_fingerprints() {
    for answer in ["No longer true", "TRUE-ish", "unknown", "notably"] {
        assert_eq!(parse_verdict(&json!(answer)), None)
    }
    assert_eq!(parse_verdict(&json!("Yes — buyers")), Some(true));
    assert_eq!(parse_verdict(&json!(false)), Some(false));
    let mut svc = json!({"docker":{"env":[{"key":"A","label":"one"}]}});
    let fingerprint = catalog_fingerprint(&svc);
    svc["docker"]["env"][0]["label"] = json!("two");
    assert_eq!(fingerprint, catalog_fingerprint(&svc));
    svc["docker"]["env"][0]["required"] = json!(true);
    assert_ne!(fingerprint, catalog_fingerprint(&svc));
    assert_ne!(
        device_hostname("lab", "node-a", 7),
        device_hostname("lab", "node-b", 7)
    );
}

#[tokio::test]
async fn preflight_counts_new_copies_online_peers_and_only_known_exits() {
    let app = routes();
    let mut f = fixture();
    let result = call(&app, PREFLIGHT, "viewer", &f, None, 200).await;
    assert_eq!(result["verdict"], "will_earn_nothing");
    assert_eq!(result["blocking"], false);
    f["workers"][0]["containers"] = json!([{"service":"honeygain","status":"RUNNING"}]);
    let path = format!("{PREFLIGHT}?worker_id=7");
    let replacing = call(&app, &path, "viewer", &f, None, 200).await;
    assert_eq!(replacing["verdict"], "check_these");
    assert_eq!(
        replacing["not_checked"],
        json!(["egress IP type", "connection speed", "available disk"])
    );
    f["deployments"][0]["spec"]["instances"] = json!(2);
    let adding = call(&app, &path, "viewer", &f, None, 200).await;
    assert_eq!(adding["findings"][0]["verdict"], "will_earn_nothing");
    f["workers"].as_array_mut().unwrap().push(
        json!({"id":8,"name":"Peer","status":"offline","system_info":{"egress_ip":"exit-home"}}),
    );
    let planned = format!("{path}&instances=1&planned=7,8,8,bad");
    let offline = call(&app, &planned, "viewer", &f, None, 200).await;
    assert_eq!(offline["verdict"], "check_these");
    f["workers"][1]["status"] = json!("online");
    let conflict = call(&app, &planned, "viewer", &f, None, 200).await;
    assert_eq!(conflict["verdict"], "will_earn_nothing");
    assert!(
        conflict["findings"][1]["message"]
            .as_str()
            .unwrap()
            .contains("Peer")
    );
    f["workers"][1]["system_info"] = json!({});
    let unknown = call(&app, &planned, "viewer", &f, None, 200).await;
    assert_eq!(unknown["verdict"], "check_these");
    call(
        &app,
        &format!("{PREFLIGHT}?worker_id=2"),
        "viewer",
        &f,
        None,
        404,
    )
    .await;
}

#[tokio::test]
async fn validate_before_recording_and_retain_only_confirmed_changes() {
    let app = routes();
    let mut f = fixture();
    let preview = call(&app, NAMES, "owner", &f, Some(json!({})), 200).await;
    assert_eq!(preview["worker"], "Lab");
    assert_eq!(
        preview["renames"][0]["new"],
        format!("cashpilot-{}", device_hostname("cashpilot", "node-a", 7))
    );
    assert_eq!(preview["missing"], json!([]));
    f["deployments"][0]["spec"]["present"] = json!([]);
    let missing = call(&app, NAMES, "owner", &f, Some(json!({})), 200).await;
    assert_eq!(missing["missing"], json!(["Email", "Password"]));
    let refusal = call(
        &app,
        DEPLOY,
        "owner",
        &f,
        Some(json!({"rename_devices":true})),
        400,
    )
    .await;
    assert_eq!(
        refusal["detail"],
        "Missing required fields: Email, Password"
    );
    let mut f = fixture();
    f["workers"][0]["observations"]["honeygain"]["targets"] = json!({"1":"0123456789abcdef"});
    let confirm = call(
        &app,
        DEPLOY,
        "owner",
        &f,
        Some(json!({"replace_existing":true})),
        409,
    )
    .await;
    assert_eq!(confirm["detail"]["error"], "confirm_deploy_targets");
    let targets = &confirm["detail"]["expected_containers"];
    assert_eq!(targets["1"], "0123456789abcdef");
    let deployed = call(
        &app,
        DEPLOY,
        "owner",
        &f,
        Some(json!({"expected_containers":targets})),
        200,
    )
    .await;
    assert_eq!(
        deployed,
        json!({"status":"deployed","container_id":"demo-copy"})
    );
    assert_eq!(
        call(&app, NAMES, "owner", &f, Some(json!({})), 200).await,
        preview
    );
    call(
        &app,
        DEPLOY,
        "owner",
        &f,
        Some(json!({"rename_devices":true,"expected_containers":targets})),
        200,
    )
    .await;
    assert_eq!(
        call(&app, NAMES, "owner", &f, Some(json!({})), 200).await["renames"],
        json!([])
    );
    assert_eq!(
        call(&routes(), NAMES, "owner", &f, Some(json!({})), 200).await,
        preview
    );
}

#[tokio::test]
async fn copy_retry_excludes_route_and_preserves_capped_copies() {
    let app = routes();
    let mut f = fixture();
    f["deployments"][0]["spec"]["route"] = json!({"proxy_id":5});
    f["proxied_copies"] = json!([
        {"slug":"honeygain","worker_id":7,"proxy_id":5,"rename_pending":true},
        {"slug":"honeygain","worker_id":7,"proxy_id":4,"rename_pending":true,"stopped_by_cap":true},
        {"slug":"honeygain","worker_id":7,"proxy_id":3,"rename_pending":true,"acknowledged":["account_risk"]}]);
    f["workers"][0]["system_info"]["proxied"] =
        json!([{"slug":"honeygain","proxy_id":3,"status":"running","held":false}]);
    f["workers"][0]["observations"]["honeygain"]["targets"] = json!({"p3":"0123456789ab"});
    let before = call(&app, NAMES, "owner", &f, Some(json!({})), 200).await;
    assert_eq!(
        before["copies"],
        json!(["proxied copy p4", "proxied copy p3"])
    );
    let result = call(
        &app,
        COPIES,
        "owner",
        &f,
        Some(json!({"expected_containers":{"p3":"0123456789ab"}})),
        200,
    )
    .await;
    assert_eq!(result["status"], "renamed");
    assert_eq!(
        result["kept_from_previous_deployment"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let after = call(&app, NAMES, "owner", &f, Some(json!({})), 200).await;
    assert_eq!(after["copies"], json!(["proxied copy p4"]));
    assert_eq!(after["renames"], before["renames"]);
    f["deployments"] = json!([]);
    call(&app, COPIES, "owner", &f, None, 409).await;
}

#[tokio::test]
async fn drift_validation_worker_choice_and_route_acknowledgement() {
    let app = routes();
    let f = fixture();
    let ignored = call(&app, IGNORE, "owner", &f, None, 200).await;
    assert_eq!(ignored, json!({"status":"ignored"}));
    call(
        &app,
        "/api/services/honeygain/drift/ignore",
        "owner",
        &f,
        None,
        422,
    )
    .await;
    call(
        &app,
        "/api/services/absent/drift/ignore?worker_id=7",
        "owner",
        &f,
        None,
        404,
    )
    .await;
    call(&app, DEPLOY, "owner", &f, None, 422).await;
    call(
        &app,
        DEPLOY,
        "owner",
        &f,
        Some(json!({"replace_existing":1})),
        422,
    )
    .await;
    call(&app, DEPLOY, "owner", &f, Some(json!({"instances":2})), 400).await;
    call(&app, DEPLOY, "owner", &json!({}), Some(json!({})), 503).await;
    let ack = call(&app, DEPLOY, "owner", &f, Some(json!({"route":3})), 400).await;
    assert_eq!(ack["detail"]["needs"], json!(["account_risk"]));
}

#[tokio::test]
async fn catalog_statuses_precede_target_selection_and_identity_uses_only_observations() {
    let app = routes();
    for (slug, status) in [
        ("gradient", 409),
        ("blockmesh", 410),
        ("peer2profit", 410),
        ("no-such-service", 404),
    ] {
        call(
            &app,
            &format!("/api/deploy/{slug}"),
            "owner",
            &json!({}),
            Some(json!({})),
            status,
        )
        .await;
    }
    let mut f = fixture();
    f["workers"][0]["observations"]["proxyrack"] =
        json!({"present":["UUID"],"identity_workers":{"UUID":[7,9]}});
    f["workers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":9,"name":"Second","status":"offline"}));
    let path = "/api/deploy/proxyrack";
    let result = call(&app, path, "owner", &f, Some(json!({})), 409).await;
    assert_eq!(result["detail"]["error"], "identity_in_use");
    assert!(
        result["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("Second")
    );
    call(
        &app,
        path,
        "owner",
        &f,
        Some(json!({"allow_shared_identity":true})),
        200,
    )
    .await;
}

#[tokio::test]
async fn preview_for_unrecorded_worker_respects_typed_name_and_hostname() {
    let app = routes();
    let mut f = fixture();
    f["deployments"] = json!([]);
    f["workers"][0]["containers"] = json!([{"slug":"honeygain","status":"running"}])
        .to_string()
        .into();
    let preview = call(&app, NAMES, "owner", &f, Some(json!({})), 200).await;
    assert_eq!(preview["renames"][0]["old"], "cashpilot-cashpilot");
    for body in [
        json!({"env":{"HONEYGAIN_DEVICE_NAME":"typed"}}),
        json!({"hostname":"chosen"}),
    ] {
        let result = call(&app, NAMES, "owner", &f, Some(body), 200).await;
        assert_eq!(result["renames"], json!([]));
        assert_eq!(result["missing"], json!([]));
    }
}

#[tokio::test]
async fn deployment_validation_reports_redacted_field_errors() {
    let app = routes();
    let int_message = "Input should be a valid integer, unable to parse string as an integer";
    let deploy = "/api/deploy/absent";
    for (path, body, location, kind, message) in [
        (
            "/api/services/honeygain/preflight?instances=invalid",
            None,
            json!(["query", "instances"]),
            "int_parsing",
            int_message,
        ),
        (
            "/api/services/honeygain/drift/ignore",
            None,
            json!(["query", "worker_id"]),
            "missing",
            "Field required",
        ),
        (
            "/api/services/honeygain/drift/ignore?worker_id=invalid",
            None,
            json!(["query", "worker_id"]),
            "int_parsing",
            int_message,
        ),
        (deploy, None, json!(["body"]), "missing", "Field required"),
        (
            "/api/deploy/absent?worker_id=invalid",
            Some(json!({})),
            json!(["query", "worker_id"]),
            "int_parsing",
            int_message,
        ),
        (
            deploy,
            Some(json!({"replace_existing": 1})),
            json!(["body", "replace_existing"]),
            "bool_type",
            "Input should be a valid boolean",
        ),
        (
            deploy,
            Some(json!({"env": {"SYNTHETIC_NAME": false}})),
            json!(["body", "env", "<environment key>"]),
            "string_type",
            "Input should be a valid string",
        ),
        (
            deploy,
            Some(json!({"instances": "invalid"})),
            json!(["body", "instances"]),
            "int_parsing",
            int_message,
        ),
        (
            deploy,
            Some(json!({"route_acknowledged": [3]})),
            json!(["body", "route_acknowledged", 0]),
            "string_type",
            "Input should be a valid string",
        ),
        (
            deploy,
            Some(json!({"expected_containers": []})),
            json!(["body", "expected_containers"]),
            "dict_type",
            "Input should be a valid dictionary",
        ),
    ] {
        let result = call(&app, path, "owner", &json!({}), body, 422).await;
        assert_eq!(
            result,
            json!({"detail":[{"type":kind,"loc":location,"msg":message}]}),
            "{path}"
        );
    }
}

#[tokio::test]
async fn deploy_routes_collect_nested_errors_in_schema_order_after_owner_check() {
    let app = routes();
    let body = json!({
        "route_acknowledged": ["first", false, 3],
        "expected_containers": {"copy": 2},
        "env": {"SYNTHETIC_KEY": ["invented value"]},
    });
    for path in [DEPLOY, NAMES, COPIES] {
        let path = format!("{path}?worker_id=invalid");
        for (role, status) in [("", 401), ("writer", 403)] {
            let response = call(&app, &path, role, &json!({}), Some(body.clone()), status).await;
            assert!(response["detail"].is_string());
        }
        let response = call(&app, &path, "owner", &json!({}), Some(body.clone()), 422).await;
        assert_eq!(
            response,
            json!({"detail":[
                {"type":"int_parsing","loc":["query","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
                {"type":"string_type","loc":["body","env","<environment key>"],"msg":"Input should be a valid string"},
                {"type":"string_type","loc":["body","expected_containers","copy"],"msg":"Input should be a valid string"},
                {"type":"string_type","loc":["body","route_acknowledged",1],"msg":"Input should be a valid string"},
                {"type":"string_type","loc":["body","route_acknowledged",2],"msg":"Input should be a valid string"}
            ]}),
            "{path}"
        );
    }
}

#[tokio::test]
async fn preflight_gpu_refusals_use_cashpilotclub_brand() {
    let app = routes();
    let missing_vendor = json!({
        "workers": [{
            "id": 1,
            "name": "box",
            "status": "online",
            "system_info": {
                "docker_available": true,
                "gpu": {"available": false, "vendors": {}}
            }
        }]
    });
    let res = call(
        &app,
        "/api/services/kryptex-etc/preflight?worker_id=1",
        "owner",
        &missing_vendor,
        None,
        200,
    )
    .await;
    let text = res.to_string();
    assert!(
        text.contains("GPU CashPilotClub can pass in"),
        "expected CashPilotClub brand in missing GPU preflight response: {text}"
    );
}

/// The account-limit finding of a deploy on worker 7, or null.
async fn account_limit(slug: &str, f: &Value, query: &str) -> Value {
    let path = format!("/api/services/{slug}/preflight?{query}");
    let body = call(&routes(), &path, "viewer", f, None, 200).await;
    body["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|finding| {
            finding["message"]
                .as_str()
                .unwrap()
                .contains("devices per account")
        })
        .cloned()
        .unwrap_or(Value::Null)
}

/// Worker 7 without the service, and `peers` other online workers that run it, each behind its
/// own address.
fn fleet(slug: &str, peers: i64) -> Value {
    let mut workers = vec![json!({"id":7,"name":"Lab","status":"online",
        "system_info":{"egress_ip":"exit-7","arch":"amd64","docker_available":true}})];
    for n in 0..peers {
        workers.push(
            json!({"id":100 + n,"name":format!("Box {n}"),"status":"online",
            "system_info":{"egress_ip":format!("exit-{}", 100 + n)},
            "containers":[{"service":slug,"status":"running"}]}),
        );
    }
    json!({"workers": workers})
}

#[tokio::test]
async fn preflight_warns_near_the_account_limit_and_says_what_goes_past_it() {
    // Honeygain allows 10 devices per account.
    for peers in [0, 7] {
        let found = account_limit("honeygain", &fleet("honeygain", peers), "worker_id=7").await;
        assert_eq!(found, Value::Null, "{peers} peers: {found}");
    }
    for (peers, total) in [(8, 9), (9, 10)] {
        let found = account_limit("honeygain", &fleet("honeygain", peers), "worker_id=7").await;
        assert_eq!(found["verdict"], "check_these", "{found}");
        assert_eq!(
            found["message"],
            format!(
                "Honeygain allows at most 10 devices per account; this deploy brings your fleet to {total} of 10."
            )
        );
    }
    let over = account_limit("honeygain", &fleet("honeygain", 10), "worker_id=7").await;
    assert_eq!(over["verdict"], "will_earn_nothing");
    assert_eq!(
        over["message"],
        "Honeygain allows at most 10 devices per account, and this deploy would bring your fleet to 11. Extra devices can be rejected or put the account at risk."
    );
}

#[tokio::test]
async fn the_account_limit_counts_planned_servers_once_and_offline_ones_never() {
    let mut f = fleet("honeygain", 9);
    // Nine run it, and worker 7 is the tenth: naming it or a running one as planned adds nothing.
    let found = account_limit("honeygain", &f, "worker_id=7&planned=7,100,101").await;
    assert_eq!(found["verdict"], "check_these", "{found}");
    // A server in the same batch that does not run it yet is one more device.
    f["workers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":8,"name":"New","status":"online","system_info":{"egress_ip":"exit-8"}}));
    let found = account_limit("honeygain", &f, "worker_id=7&planned=7,8").await;
    assert_eq!(found["verdict"], "will_earn_nothing", "{found}");
    // One that is offline is not counted, planned or not.
    f["workers"].as_array_mut().unwrap().last_mut().unwrap()["status"] = json!("offline");
    f["workers"][1]["status"] = json!("offline");
    let found = account_limit("honeygain", &f, "worker_id=7&planned=7,8").await;
    assert_eq!(found["verdict"], "check_these", "{found}");
    assert!(found["message"].as_str().unwrap().contains("9 of 10"));
}

#[tokio::test]
async fn replacing_a_device_does_not_count_it_twice() {
    let mut f = fleet("honeygain", 9);
    f["workers"][0]["containers"] = json!([{"service":"honeygain","status":"running"}]);
    f["deployments"] = json!([{"slug":"honeygain","worker_id":7,"spec":{"env":{}}}]);
    // Ten devices before and after the redeploy of worker 7.
    let found = account_limit("honeygain", &f, "worker_id=7").await;
    assert!(
        found["message"].as_str().unwrap().contains("10 of 10"),
        "{found}"
    );
    // A second copy on worker 7 is the eleventh.
    f["deployments"][0]["spec"]["instances"] = json!(2);
    let found = account_limit("honeygain", &f, "worker_id=7").await;
    assert_eq!(found["verdict"], "will_earn_nothing", "{found}");
}

#[tokio::test]
async fn a_service_without_an_account_limit_is_never_near_one() {
    // EarnApp says there is no limit (0), Traffmonetizer says nothing.
    for slug in ["earnapp", "traffmonetizer"] {
        let found = account_limit(slug, &fleet(slug, 30), "worker_id=7").await;
        assert_eq!(found, Value::Null, "{slug}: {found}");
    }
}
