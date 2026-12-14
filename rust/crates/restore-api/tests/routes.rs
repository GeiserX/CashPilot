use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_restore_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const UPLOAD: &str = "/api/restore/upload";
const RESTORE: &str = "/api/restore";
const OWNER: Option<(i64, &str)> = Some((7, "owner"));
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn fixture() -> Value {
    json!({
        "simulation":true, "now":1000,
        "upload":{"bytes":2048,"sha256":SHA,"valid_header":true,"header_bytes":128,
            "version":1,"mode":"passphrase","slug":"mysterium","made_on":"box-a"},
        "workers":[
            {"id":1,"name":"box-a","status":"online","features":["state_restore"]},
            {"id":2,"name":"box-b","status":"online","features":["state_restore"],"plain_http":true},
            {"id":3,"android":true},{"id":4,"desktop":true}
        ],
        "phrase_present":true, "step_up":"confirmed",
        "outcome":{"kind":"restored","files":3,"started":false}
    })
}

async fn post(
    app: &Router,
    path: &str,
    caller: Option<(i64, &str)>,
    obs: &Value,
    body: &str,
    length: Option<&str>,
    status: u16,
) -> Value {
    let mut builder = Request::post(path);
    if let Some((uid, role)) = caller {
        builder = builder.extension(Caller {
            uid,
            role: role.to_owned(),
        });
    }
    if !obs.is_null() {
        builder = builder.extension(Fixture(obs.clone()));
    }
    if let Some(length) = length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    let result = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    assert_eq!(result.headers()["x-cashpilot-dry-run"], "true");
    assert_eq!(result.headers()[header::CONTENT_TYPE], "application/json");
    let code = result.status().as_u16();
    let data: Value =
        serde_json::from_slice(&to_bytes(result.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{data}");
    data
}

async fn upload(app: &Router, f: &Value) -> Value {
    post(app, UPLOAD, OWNER, f, "", None, 200).await
}

async fn restore(app: &Router, f: &Value, body: &Value, status: u16) -> Value {
    post(app, RESTORE, OWNER, f, &body.to_string(), None, status).await
}

fn choice(id: &Value, worker: i64) -> Value {
    json!({"upload_id":id,"worker_id":worker,"confirm_name":"  MYstNOdes ","allow_plain_http":true})
}

#[tokio::test]
async fn guards_precede_body_and_fixture_validation() {
    for path in [UPLOAD, RESTORE] {
        for (caller, code, detail) in [
            (None, 401, "Not authenticated"),
            (Some((1, "reader")), 403, "Read-only token"),
            (
                Some((1, "fleet")),
                403,
                "The fleet key only enrolls workers",
            ),
            (Some((1, "viewer")), 403, "Owner access required"),
            (Some((1, "writer")), 403, "Owner access required"),
            (
                Some((0, "owner")),
                403,
                "Sign in to the dashboard as the owner to see device ids",
            ),
        ] {
            assert_eq!(
                post(&routes(), path, caller, &Value::Null, "[", None, code).await,
                json!({"detail":detail})
            );
        }
        post(&routes(), path, OWNER, &Value::Null, "", None, 501).await;
        post(
            &routes(),
            path,
            OWNER,
            &json!({"simulation":false}),
            "",
            None,
            501,
        )
        .await;
    }
    post(&routes(), UPLOAD, OWNER, &fixture(), "{}", None, 400).await;
    for body in [
        "[",
        "[]",
        "null",
        r#"{"simulation":true}"#,
        r#"{"outcome":{}}"#,
    ] {
        assert_eq!(
            post(&routes(), RESTORE, OWNER, &fixture(), body, None, 400).await,
            json!({"detail":"Expected a JSON object."})
        );
    }
}

#[tokio::test]
async fn upload_validation_and_caps_do_not_occupy_slots_on_failure() {
    let app = routes();
    post(&app, UPLOAD, OWNER, &fixture(), "", Some("68157441"), 413).await;
    for (field, value, status, fragment) in [
        ("bytes", json!(68157441), 413, "larger"),
        ("stalled", json!(true), 408, "stopped"),
        ("header_bytes", json!(65537), 400, "Not a CashPilot backup"),
        ("header_bytes", json!(2048), 400, "CashPilotClub"),
        ("valid_header", json!(false), 400, "CashPilotClub"),
        ("version", json!(2), 400, "version 2"),
        ("mode", json!("key"), 400, "sealed to a key"),
        ("slug", json!("custom"), 400, "catalog"),
        ("slug", json!("storj"), 400, "command line"),
        ("slug", json!("sia-hostd"), 400, "host folder"),
        ("slug", json!("honeygain"), 400, "keeps nothing"),
    ] {
        let mut f = fixture();
        f["upload"][field] = value;
        let result = post(&app, UPLOAD, OWNER, &f, "", None, status).await;
        assert!(
            result["detail"].as_str().unwrap().contains(fragment),
            "{result}"
        );
    }
    let mut f = fixture();
    f["upload"]["bytes"] = json!(68157440);
    f["upload"]["header_bytes"] = json!(65536);
    post(&app, UPLOAD, OWNER, &f, "", Some("68157440"), 200).await;
    f["receiving"] = json!(3);
    post(&app, UPLOAD, OWNER, &f, "", Some("68157441"), 429).await;
    f["now"] = json!(1900);
    upload(&app, &f).await;
}

#[tokio::test]
async fn preview_rechecks_roles_ownership_workers_and_expiration() {
    let app = routes();
    let mut f = fixture();
    let p = upload(&app, &f).await;
    assert_eq!(
        p,
        json!({
            "upload_id":"simulation-1","slug":"mysterium","service":"MystNodes","bytes":2048,"sha256":SHA,
            "known":false,"history":[],"live_ids":[],"live_on":[],"runs_on":[],"container":"cashpilot-mysterium",
            "creates":[{"target":"/var/lib/mysterium-node","volume":"mysterium-data"}],
            "workers":[{"id":1,"name":"box-a","ok":true,"why":"","plain_http":false},
                {"id":2,"name":"box-b","ok":true,"why":"","plain_http":true}]
        })
    );
    let mut body = choice(&p["upload_id"], 1);
    post(
        &app,
        RESTORE,
        Some((8, "owner")),
        &f,
        &body.to_string(),
        None,
        404,
    )
    .await;
    restore(&routes(), &f, &body, 404).await;
    for value in [json!(true), json!("1"), json!(1.0), Value::Null] {
        body["worker_id"] = value;
        assert_eq!(
            restore(&app, &f, &body, 400).await["detail"],
            "worker_id must be a number."
        );
    }
    f["inflight"] = json!("b".repeat(64));
    restore(&app, &f, &body, 409).await;
    f["inflight"] = Value::Null;
    for id in [3, 4, 5] {
        restore(&app, &f, &choice(&p["upload_id"], id), 404).await;
    }
    body["worker_id"] = json!(1);
    f["workers"][0]["status"] = json!("offline");
    assert_eq!(
        restore(&app, &f, &body, 409).await["detail"],
        "Cannot restore on box-a: offline."
    );
    f["workers"][0]["status"] = json!("online");
    f["workers"][0]["features"] = json!([]);
    assert_eq!(
        restore(&app, &f, &body, 409).await["detail"],
        "Cannot restore on box-a: its worker is too old to restore; update it."
    );
    f["now"] = json!(1901);
    f["inflight"] = json!(SHA);
    restore(&app, &f, &body, 409).await;
    f["inflight"] = Value::Null;
    restore(&app, &f, &body, 404).await;
}

#[tokio::test]
async fn ordered_prompts_allow_retry_then_consume_once() {
    let app = routes();
    let mut f = fixture();
    let id = upload(&app, &f).await["upload_id"].clone();
    let mut body = json!({"upload_id":id,"worker_id":2,"allow_plain_http":1});
    f["phrase_present"] = json!(false);
    f["step_up"] = json!("missing");
    assert_eq!(
        restore(&app, &f, &body, 400).await["detail"]["error"],
        "restore_plain_http"
    );
    body["allow_plain_http"] = json!(true);
    assert_eq!(
        restore(&app, &f, &body, 400).await["detail"]["error"],
        "restore_confirm_required"
    );
    body["confirm_name"] = json!("  MYSTERIUM ");
    assert_eq!(
        restore(&app, &f, &body, 400).await["detail"],
        "Enter the passphrase the backup was made with."
    );
    f["phrase_present"] = json!(true);
    assert_eq!(
        restore(&app, &f, &body, 403).await["detail"]["error"],
        "step_up_required"
    );
    f["step_up"] = json!("failed");
    assert_eq!(
        restore(&app, &f, &body, 403).await["detail"]["error"],
        "step_up_failed"
    );
    f["step_up"] = json!("limited");
    restore(&app, &f, &body, 429).await;
    f["step_up"] = json!("confirmed");
    f["outcome"] = Value::Null;
    restore(&app, &f, &body, 501).await;
    f["outcome"] = fixture()["outcome"].clone();
    assert_eq!(
        restore(&app, &f, &body, 200).await,
        json!({
            "status":"restored","service":"MystNodes","worker":"box-b",
            "files":3,"targets":["/var/lib/mysterium-node"],"started":false
        })
    );
    restore(&app, &f, &body, 404).await;
    let p = upload(&app, &f).await;
    assert_eq!(p["known"], true);
    assert_eq!(
        p["history"],
        json!([{"what":"restored here","worker":"box-b","when":"1970-01-01 00:16:40"}])
    );
    restore(
        &app,
        &f,
        &json!({"upload_id":p["upload_id"],"worker_id":1}),
        200,
    )
    .await;
}

#[tokio::test]
async fn started_receipt_uses_the_known_service_and_selected_destination() {
    let app = routes();
    let mut f = fixture();
    f["upload"]["slug"] = json!("anyone-protocol");
    f["ledger"] = json!([{
        "slug":"anyone-protocol","sha256":SHA,"source":"export","worker_id":12,"first_seen":10
    }]);
    f["outcome"] = json!({"kind":"restored","files":11,"started":true});
    let preview = upload(&app, &f).await;
    let selection = json!({"upload_id":preview["upload_id"],"worker_id":1});
    assert_eq!(
        restore(&app, &f, &selection, 200).await,
        json!({
            "status":"restored","service":"Anyone Protocol","worker":"box-a",
            "files":11,"targets":["/var/lib/anon"],"started":true
        })
    );
    restore(&app, &f, &selection, 404).await;
}

#[tokio::test]
async fn history_links_only_related_rows_and_releases_only_on_complete_newer_evidence() {
    let app = routes();
    let mut f = fixture();
    f["ledger"] = json!([
        {"slug":"mysterium","sha256":SHA,"worker_id":9,"source":"export","origin":"node","first_seen":1},
        {"slug":"mysterium","sha256":"b".repeat(64),"worker_id":2,"source":"restore","origin":"node","first_seen":2,"last_seen":10,"here":"old"},
        {"slug":"mysterium","sha256":"c".repeat(64),"worker_id":1,"source":"pending","origin":"other","first_seen":3}
    ]);
    f["workers"][1]["deployed"] = json!(["mysterium"]);
    f["workers"][1]["heartbeat"] = json!(11);
    f["workers"][1]["states"] = json!({"mysterium":["new",null]});
    let p = upload(&app, &f).await;
    assert_eq!(p["known"], true);
    assert_eq!(p["live_ids"], json!([2]));
    assert_eq!(p["runs_on"], json!(["box-b"]));
    assert_eq!(
        p["history"],
        json!([
            {"what":"made here","worker":"a removed worker (#9)","when":"1970-01-01 00:00:01"},
            {"what":"another backup of this node restored here","worker":"box-b","when":"1970-01-01 00:00:02"}
        ])
    );
    let body = choice(&p["upload_id"], 1);
    f["workers"][1]["states"]["mysterium"] = json!(["new"]);
    f["workers"][1]["partial"] = json!(true);
    restore(&app, &f, &body, 409).await;
    f["workers"][1]["partial"] = json!(false);
    f["workers"][1]["heartbeat"] = json!(10);
    restore(&app, &f, &body, 409).await;
    f["workers"][1]["heartbeat"] = json!(11);
    restore(&app, &f, &body, 200).await;
}

#[tokio::test]
async fn unknown_file_can_only_add_conflicts_and_precedes_target_refusals() {
    let app = routes();
    let mut f = fixture();
    f["workers"][0]["runs"] = json!(["mysterium"]);
    f["workers"][1]["status"] = json!("offline");
    let p = upload(&app, &f).await;
    assert_eq!(p["known"], false);
    assert_eq!(p["live_on"], json!(["box-a"]));
    assert_eq!(p["workers"][1]["why"], "offline");
    let detail = restore(&app, &f, &choice(&p["upload_id"], 2), 409).await;
    assert!(
        detail["detail"]
            .as_str()
            .unwrap()
            .contains("identity already runs on box-a.")
    );
    assert_eq!(
        restore(&app, &f, &choice(&p["upload_id"], 1), 409).await["detail"],
        "Cannot restore on box-a: it already runs MystNodes."
    );
}

#[tokio::test]
async fn lost_answer_holds_other_workers_until_same_worker_retry() {
    let app = routes();
    let mut f = fixture();
    f["outcome"] = json!({"kind":"timeout"});
    let p = upload(&app, &f).await;
    let body = choice(&p["upload_id"], 1);
    restore(&app, &f, &body, 504).await;
    restore(&app, &f, &body, 404).await;
    let p = upload(&app, &f).await;
    assert_eq!(p["live_ids"], json!([1]));
    assert_eq!(p["known"], false);
    assert_eq!(p["history"][0]["what"], "restore sent here, no answer yet");
    restore(&app, &fixture(), &choice(&p["upload_id"], 2), 409).await;
    restore(&app, &fixture(), &choice(&p["upload_id"], 1), 200).await;
    let p = upload(&app, &f).await;
    assert_eq!(p["history"].as_array().unwrap().len(), 1);
    assert_eq!(p["live_ids"], json!([]));
}

#[tokio::test]
async fn definitive_failures_consume_without_history() {
    let app = routes();
    for (kind, code) in [
        ("volume_exists", 409),
        ("unreachable", 503),
        ("changed", 409),
        ("not_enrolled", 409),
    ] {
        let mut f = fixture();
        f["outcome"] = json!({"kind":kind});
        let p = upload(&app, &f).await;
        assert_eq!(p["history"], json!([]));
        let body = choice(&p["upload_id"], 1);
        restore(&app, &f, &body, code).await;
        restore(&app, &f, &body, 404).await;
    }
    let mut f = fixture();
    let p = upload(&app, &f).await;
    assert_eq!(p["history"], json!([]));
    f["plain_http_now"] = json!(true);
    let body = json!({"upload_id":p["upload_id"],"worker_id":1,"confirm_name":"MystNodes"});
    assert_eq!(
        restore(&app, &f, &body, 400).await["detail"]["error"],
        "restore_plain_http"
    );
    restore(&app, &f, &body, 404).await;
    let p = upload(&app, &fixture()).await;
    assert_eq!(p["history"], json!([]));
}
