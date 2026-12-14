use axum::{body::Body, body::to_bytes, http::Request};
use cashpilot_deployment_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn fixture() -> Value {
    json!({
        "workers":[{"id":7,"name":"Lab","client_id":"node-a","status":"online","url":"invented",
            "system_info":{"egress_ip":"exit-home","arch":"amd64","docker_available":true,"features":["proxy_tunnel","proxied_if_running"]},
            "observations":{"honeygain":{"container_id":"demo-copy","targets":{"1":"0123456789abcdef"}}}}],
        "deployments":[{"slug":"honeygain","worker_id":7,"spec":{"env":{"HONEYGAIN_DEVICE_NAME":"cashpilot-cashpilot"},"present":["HONEYGAIN_EMAIL","HONEYGAIN_PASSWORD"]}}]
    })
}

async fn deploy(body: Value) -> (u16, Value) {
    post("/api/deploy/honeygain", fixture(), body).await
}

async fn post(path: &str, f: Value, body: Value) -> (u16, Value) {
    call(&routes(), path, &f, body).await
}

/// The sender refuses a malformed expected id with 422 before it compares targets
/// (app/main.py:9195-9196 at c3c833f, `_DEPLOY_TARGET_ID`).
#[tokio::test]
async fn malformed_expected_container_is_422_before_target_check() {
    for bad in ["bad", "0123456789ABCDEF", "0123456789a", ""] {
        let (status, body) = deploy(json!({"expected_containers":{"1":bad}})).await;
        assert_eq!(status, 422, "{bad:?} {body}");
        assert!(body["detail"].is_string(), "{body}");
    }
    let (status, body) = deploy(json!({"expected_containers":{"1":"0123456789abcdef"}})).await;
    assert_eq!(status, 200, "{body}");
}

/// A direct approval of a specific container is refused when no container is
/// reported: an absent target reads "none" (app/orchestrator.py:519-524).
#[tokio::test]
async fn approval_of_a_vanished_target_is_refused() {
    let mut f = fixture();
    f["workers"][0]["observations"]["honeygain"]["targets"] = json!({});
    let approved = json!({"expected_containers":{"1":"0123456789abcdef"}});
    let (status, body) = post("/api/deploy/honeygain", f.clone(), approved).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["detail"]["current_container"], "none", "{body}");
    // A fresh deploy, with no approval and no container, stays valid.
    let (status, body) = post("/api/deploy/honeygain", f, json!({})).await;
    assert_eq!(status, 200, "{body}");
}

/// A stale explicit approval gets the changed-target refusal with the current id,
/// not a second confirmation prompt (app/worker_api.py:2655-2659, app/main.py:8460-8466).
#[tokio::test]
async fn stale_explicit_approval_is_deploy_target_changed() {
    let (status, body) = deploy(json!({"expected_containers":{"1":"fedcba9876543210"}})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["detail"]["error"], "deploy_target_changed", "{body}");
    assert_eq!(body["detail"]["current_container"], "0123456789abcdef");
    // The initial review still asks for confirmation.
    let (status, body) = deploy(json!({"replace_existing":true})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["detail"]["error"], "confirm_deploy_targets", "{body}");
}

const COPIES: &str = "/api/deploy/honeygain/device-names/copies";
const NAMES: &str = "/api/deploy/honeygain/device-names";

/// A pending copy p3 through proxy 3, reported running, observed at its approved id.
fn copy_fixture() -> Value {
    let mut f = fixture();
    f["proxies"] = json!([{"id":3,"kind":"socks5","state":{}}]);
    f["proxied_copies"] = json!([
        {"slug":"honeygain","worker_id":7,"proxy_id":3,"rename_pending":true,"acknowledged":["account_risk"]}]);
    f["workers"][0]["system_info"]["proxied"] =
        json!([{"slug":"honeygain","proxy_id":3,"status":"running","held":false}]);
    f["workers"][0]["observations"]["honeygain"]["targets"] = json!({"p3":"0123456789ab"});
    f
}

/// Runs one copy refresh on a fresh app and says what it noted and whether p3 stays pending.
async fn refresh(f: &Value) -> (Value, bool) {
    let app = routes();
    let approved = json!({"expected_containers":{"p3":"0123456789ab"}});
    let (status, result) = call(&app, COPIES, f, approved).await;
    assert_eq!(status, 200, "{result}");
    let (status, names) = call(&app, NAMES, f, json!({})).await;
    assert_eq!(status, 200, "{names}");
    let pending = names["copies"] == json!(["proxied copy p3"]);
    (result["kept_from_previous_deployment"].clone(), pending)
}

async fn call(app: &axum::Router, path: &str, f: &Value, body: Value) -> (u16, Value) {
    let req = Request::post(path)
        .extension(Caller {
            uid: 17,
            role: "owner".to_owned(),
        })
        .extension(Fixture(f.clone()))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let data = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap())
}

#[tokio::test]
async fn copy_refresh_clears_pending_only_when_every_check_passes() {
    let (notes, pending) = refresh(&copy_fixture()).await;
    assert_eq!(notes, json!([]), "control: a matching approval clears p3");
    assert!(!pending);
}

/// A WireGuard copy on a worker without `proxy_wireguard` keeps its old name
/// (app/main.py:10078-10084, `_require_kind_feature` at app/main.py:9633-9636).
#[tokio::test]
async fn copy_refresh_keeps_wireguard_copy_on_old_worker() {
    let mut f = copy_fixture();
    f["proxies"][0]["kind"] = json!("wireguard");
    let (notes, pending) = refresh(&f).await;
    assert!(pending, "{notes}");
    assert!(
        notes[0]
            .as_str()
            .unwrap()
            .contains("too old for a WireGuard VPN"),
        "{notes}"
    );
    f["workers"][0]["system_info"]["features"] =
        json!(["proxy_tunnel", "proxied_if_running", "proxy_wireguard"]);
    assert!(
        !refresh(&f).await.1,
        "a worker with proxy_wireguard clears p3"
    );
}

/// A capped proxy keeps the copy pending even before the stop marked its row
/// (app/main.py:10108-10109).
#[tokio::test]
async fn copy_refresh_keeps_copy_behind_capped_proxy() {
    let mut f = copy_fixture();
    f["proxies"][0]["state"] = json!({"capped_at":"2026-12-13T00:00:00Z"});
    let (notes, pending) = refresh(&f).await;
    assert!(pending, "{notes}");
    assert!(
        notes[0].as_str().unwrap().contains("traffic cap"),
        "{notes}"
    );
}

/// An approved id with no observed container reads "none" and never matches
/// (app/orchestrator.py:519-524 under `_send_worker_deploy`).
#[tokio::test]
async fn copy_refresh_keeps_copy_whose_target_is_not_observed() {
    let mut f = copy_fixture();
    f["workers"][0]["observations"]["honeygain"]["targets"] = json!({});
    let (notes, pending) = refresh(&f).await;
    assert!(pending, "{notes}");
    assert_eq!(notes.as_array().unwrap().len(), 1, "{notes}");
}
