use axum::{
    Router,
    body::{Body, HttpBody, to_bytes},
    http::Request,
};
use cashpilot_restore_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const UPLOAD: &str = "/api/restore/upload";
const RESTORE: &str = "/api/restore";
const SHA_LOWER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_UPPER: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn fixture() -> Value {
    json!({
        "simulation": true,
        "now": 1000,
        "upload": {
            "bytes": 2048,
            "sha256": SHA_LOWER,
            "valid_header": true,
            "header_bytes": 128,
            "version": 1,
            "mode": "passphrase",
            "slug": "mysterium",
            "made_on": "box-a"
        },
        "workers": [
            {"id": 1, "name": "box-a", "status": "online", "features": ["state_restore"]},
            {"id": 2, "name": "box-b", "status": "online", "features": ["state_restore"]}
        ],
        "phrase_present": true,
        "step_up": "confirmed",
        "outcome": {"kind": "restored", "files": 3, "started": false}
    })
}

async fn send(app: &Router, path: &str, obs: &Value, body: Body, status: u16) -> Value {
    let req = Request::post(path)
        .extension(Caller {
            uid: 7,
            role: "owner".to_owned(),
        })
        .extension(Fixture(obs.clone()))
        .body(body)
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.headers()["x-cashpilot-dry-run"], "true");
    let code = res.status().as_u16();
    let data: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{data}");
    data
}

#[tokio::test]
async fn uppercase_digests_in_inflight_and_ledger_match_upload() {
    let app = routes();
    let mut f = fixture();
    f["upload"]["sha256"] = json!(SHA_UPPER);
    f["ledger"] = json!([
        {
            "slug": "mysterium",
            "sha256": SHA_UPPER,
            "worker_id": 1,
            "source": "export",
            "first_seen": 1
        }
    ]);
    f["workers"][0]["runs"] = json!(["mysterium"]);

    let preview = send(&app, UPLOAD, &f, Body::empty(), 200).await;
    assert_eq!(preview["sha256"], SHA_LOWER);
    assert_eq!(preview["known"], true);
    assert_eq!(preview["live_ids"], json!([1]));

    // Advance past TTL with an uppercase inflight digest: the upload must be
    // retained and restore must return 409 (in-flight), not 404.
    f["now"] = json!(1901);
    f["inflight"] = json!(SHA_UPPER);
    let body = json!({
        "upload_id": preview["upload_id"],
        "worker_id": 2,
        "confirm_name": "MystNodes"
    });
    send(&app, RESTORE, &f, Body::from(body.to_string()), 409).await;
}

#[tokio::test]
async fn generated_origin_does_not_collide_with_fixture_origin() {
    let app = routes();
    let mut f = fixture();
    // Unrelated pending fixture rows with synthetic labels that match
    // generated upload IDs or internal prefixes.
    f["ledger"] = json!([
        {
            "slug": "mysterium",
            "sha256": "b".repeat(64),
            "worker_id": 2,
            "source": "pending",
            "origin": "simulation-1",
            "first_seen": 5
        },
        {
            "slug": "mysterium",
            "sha256": "c".repeat(64),
            "worker_id": 2,
            "source": "pending",
            "origin": "g:simulation-1",
            "first_seen": 6
        }
    ]);

    // First upload has no known origin; restoring it assigns a generated origin.
    let first = send(&app, UPLOAD, &f, Body::empty(), 200).await;
    assert_eq!(first["upload_id"], "simulation-1");
    let body = json!({
        "upload_id": first["upload_id"],
        "worker_id": 1,
        "confirm_name": "MystNodes"
    });
    send(&app, RESTORE, &f, Body::from(body.to_string()), 200).await;

    // Next preview of the same file must NOT link the unrelated fixture rows
    // whose origin is "simulation-1" or "g:simulation-1".
    let second = send(&app, UPLOAD, &f, Body::empty(), 200).await;
    assert_eq!(second["history"].as_array().unwrap().len(), 1);
    assert_eq!(second["history"][0]["worker"], "box-a");
    assert_eq!(second["live_ids"], json!([]));

    // Explicit fixture origins still link related rows.
    f["upload"]["sha256"] = json!("b".repeat(64));
    f["ledger"].as_array_mut().unwrap().push(json!({
        "slug": "mysterium",
        "sha256": "d".repeat(64),
        "worker_id": 1,
        "source": "export",
        "origin": "simulation-1",
        "first_seen": 7
    }));
    let linked = send(&app, UPLOAD, &f, Body::empty(), 200).await;
    assert_eq!(linked["history"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn upload_accepts_zero_byte_stream_and_rejects_nonempty_stream() {
    let app = routes();
    let f = fixture();

    let empty_stream = Body::from_stream(Body::empty().into_data_stream());
    assert!(!empty_stream.is_end_stream());
    send(&app, UPLOAD, &f, empty_stream, 200).await;

    let nonempty_stream = Body::from_stream(Body::from("x").into_data_stream());
    assert!(!nonempty_stream.is_end_stream());
    let err = send(&app, UPLOAD, &f, nonempty_stream, 400).await;
    assert_eq!(
        err["detail"],
        "Only synthetic upload metadata is supported."
    );
}

#[tokio::test]
async fn restore_validates_full_fixture_before_body_limit() {
    let app = routes();
    let oversized = format!("{{\"pad\":\"{}\"}}", "a".repeat(17 * 1024));

    let mut invalid = fixture();
    invalid["now"] = json!("invalid");
    send(&app, RESTORE, &invalid, Body::from(oversized.clone()), 501).await;

    let err = send(&app, RESTORE, &fixture(), Body::from(oversized), 400).await;
    assert_eq!(err["detail"], "Expected a JSON object.");
}
