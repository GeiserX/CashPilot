use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_restore_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn fixture(now: i64) -> Value {
    json!({
        "simulation":true, "now":now,
        "upload":{"bytes":2048,"sha256":SHA,"valid_header":true,"header_bytes":128,
            "version":1,"mode":"passphrase","slug":"mysterium","made_on":"box-a"},
        "workers":[
            {"id":1,"name":"box-a","status":"online","features":["state_restore"]},
            {"id":2,"name":"box-b","status":"online","features":["state_restore"]}
        ],
        "phrase_present":true, "step_up":"confirmed",
        "outcome":{"kind":"restored","files":3,"started":false}
    })
}

async fn post(app: &Router, path: &str, obs: &Value, body: String, status: u16) -> Value {
    let request = Request::post(path)
        .extension(Caller {
            uid: 7,
            role: "owner".to_owned(),
        })
        .extension(Fixture(obs.clone()))
        .body(Body::from(body))
        .unwrap();
    let result = app.clone().oneshot(request).await.unwrap();
    let code = result.status().as_u16();
    let data: Value =
        serde_json::from_slice(&to_bytes(result.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{data}");
    data
}

async fn preview(app: &Router, f: &Value) -> Value {
    post(app, "/api/restore/upload", f, String::new(), 200).await
}

async fn restore(app: &Router, f: &Value, id: &Value, worker: i64, status: u16) -> Value {
    let body = json!({"upload_id":id,"worker_id":worker,
        "confirm_name":"MystNodes","allow_plain_http":true});
    post(app, "/api/restore", f, body.to_string(), status).await
}

fn pending(first_seen: i64) -> Value {
    json!({"slug":"mysterium","sha256":SHA,"worker_id":1,"source":"pending",
        "origin":"o","first_seen":first_seen})
}

// The oracle settles only the pending rows present when the retry succeeded
// (app/main.py:17924-17927); a later attempt stays 'pending' and holds its box.
#[tokio::test]
async fn older_success_does_not_hide_a_newer_pending_attempt() {
    for later in [1100, 1000] {
        let app = routes();
        let f = fixture(1000);
        let p = preview(&app, &f).await;
        restore(&app, &f, &p["upload_id"], 1, 200).await;
        let mut f = fixture(1200);
        f["ledger"] = json!([pending(later)]);
        let p = preview(&app, &f).await;
        assert_eq!(p["live_ids"], json!([1]), "first_seen {later}: {p}");
        assert_eq!(p["history"].as_array().unwrap().len(), 2, "{p}");
        restore(&app, &f, &p["upload_id"], 2, 409).await;
    }
}

// Rows the retry did settle stay hidden: those in its ledger, and older ones.
#[tokio::test]
async fn success_still_settles_the_attempts_it_saw() {
    for (seen, later) in [(Some(pending(1000)), pending(1000)), (None, pending(900))] {
        let app = routes();
        let mut f = fixture(1000);
        if let Some(seen) = seen {
            f["ledger"] = json!([seen]);
        }
        let p = preview(&app, &f).await;
        restore(&app, &f, &p["upload_id"], 1, 200).await;
        let mut f = fixture(1200);
        f["ledger"] = json!([later]);
        let p = preview(&app, &f).await;
        assert_eq!(p["history"].as_array().unwrap().len(), 1, "{p}");
        assert_eq!(p["live_ids"], json!([]), "{p}");
    }
}
