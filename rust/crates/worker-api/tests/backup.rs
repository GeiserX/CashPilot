use axum::{
    Extension,
    body::{Body, to_bytes},
    http::Request,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const EXPORT: &str = "/api/containers/proxybase-xyz/backup";
const VERIFY: &str = "/api/containers/proxybase-xyz/backup/verify";
const RESTORE: &str = "/api/containers/proxybase-xyz/restore";
const PLACEHOLDER: &str = "synthetic-12";

async fn send(request: Request<Body>, obs: Value, status: u16) -> Value {
    let response = routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"backup":obs}))))
        .oneshot(request)
        .await
        .unwrap();
    let actual = response.status().as_u16();
    let data = to_bytes(response.into_body(), 65536).await.unwrap();
    let result: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(actual, status, "{result}");
    assert!(!result.to_string().contains(PLACEHOLDER));
    result
}

async fn post(path: &str, body: Value, obs: Value, status: u16) -> Value {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(request, obs, status).await
}

async fn export(obs: Value) -> Value {
    post(EXPORT, json!({"passphrase":PLACEHOLDER}), obs, 200).await["bundle_b64"].clone()
}

fn spec(bundle: Value) -> Value {
    json!({"image": env!("REPLAY_PROXYBASE_XYZ"),
        "command":"proxybase-cli seller start --foreground",
        "volumes":{"proxybase-data":{"bind":"/home/proxybase/.proxybase/"}},
        "passphrase":PLACEHOLDER,"approval":"placeholder","bundle_b64":bundle})
}

fn sample() -> Value {
    json!({".proxybase":{
        ".":["dir",493,0,0,""],
        "sample-a":["file",384,1000,1000,"digest-a"],
        "sample-b":["file",384,1000,1000,"digest-b"],
        "alias":["symlink",511,1000,1000,"sample-a"]
    }})
}

#[tokio::test(flavor = "current_thread")]
async fn export_wraps_only_metadata_and_a_digest_and_preserves_the_read_fingerprint() {
    let result = post(
        EXPORT,
        json!({"passphrase":PLACEHOLDER}),
        json!({"state_id":"read-id","live":sample(),"worker":"box-a"}),
        200,
    )
    .await;
    assert_eq!(result["slug"], "proxybase-xyz");
    assert_eq!(result["targets"], json!(["/home/proxybase/.proxybase"]));
    assert_eq!(result["state_id"], "read-id");
    let bytes = STANDARD
        .decode(result["bundle_b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(result["bytes"], bytes.len());
    let n = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let header: Value = serde_json::from_slice(&bytes[4..4 + n]).unwrap();
    assert_eq!(header["metadata"]["worker"], "box-a");
    assert_eq!(header["synthetic"], true);
    assert_eq!(header["mode"], "passphrase");
    for excluded in [PLACEHOLDER, "digest-a", "sample-b"] {
        assert!(!String::from_utf8_lossy(&bytes).contains(excluded));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn exactly_one_target_and_the_unicode_character_minimum_are_enforced() {
    for body in [
        json!({}),
        json!({"passphrase":PLACEHOLDER,"recipient_public_key":"bad"}),
    ] {
        let result = post(EXPORT, body, json!({}), 400).await;
        assert_eq!(
            result["detail"],
            "Provide exactly one of a passphrase or a recipient public key."
        );
    }
    let short = post(EXPORT, json!({"passphrase":"é".repeat(11)}), json!({}), 400).await;
    assert!(short["detail"].as_str().unwrap().contains("12 characters"));
    let backup = post(EXPORT, json!({"passphrase":"é".repeat(12)}), json!({}), 200).await;
    assert_eq!(backup["state_id"], Value::Null);
    for key in ["z".repeat(64), "f".repeat(63), "0".repeat(64)] {
        post(EXPORT, json!({"recipient_public_key":key}), json!({}), 400).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_model_fields_are_rejected_without_repeating_inputs() {
    for (path, field) in [
        (EXPORT, "passphrase"),
        (VERIFY, "recipient_private_key"),
        (VERIFY, "bundle_b64"),
    ] {
        let error = post(path, json!({(field):[PLACEHOLDER]}), json!({}), 422).await;
        assert_eq!(error["detail"][0]["loc"], json!(["body", field]));
        assert_eq!(error["detail"][0]["type"], "string_type");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn critical_state_read_failures_precede_export_validation_and_opening() {
    let bundle = export(json!({})).await;
    for (read, status) in [
        ("missing", 400),
        ("restoring", 409),
        ("unfinished", 409),
        ("deploying", 409),
        ("unavailable", 503),
        ("failed", 500),
    ] {
        let error = post(EXPORT, json!({}), json!({"read":read}), status).await;
        let verify = post(
            VERIFY,
            json!({"bundle_b64":bundle}),
            json!({"read":read}),
            status,
        )
        .await;
        assert_eq!(error, verify);
    }
    let plain = post(
        "/api/containers/honeygain/backup",
        json!({}),
        json!({}),
        400,
    )
    .await;
    assert!(
        plain["detail"]
            .as_str()
            .unwrap()
            .contains("no critical_volumes")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn export_and_archive_caps_are_inclusive_and_size_accumulates_in_target_order() {
    let body = json!({"passphrase":PLACEHOLDER});
    let path = "/api/containers/storj/backup";
    let mut obs = json!({"sizes":{"/app/identity":1,"/app/config":67108863},"entry_count":20000,"unpacked_bytes":268435456});
    let result = post(path, body.clone(), obs.clone(), 200).await;
    assert_eq!(result["targets"], json!(["/app/config", "/app/identity"]));
    obs["sizes"]["/app/identity"] = json!(2);
    let over = post(path, body.clone(), obs, 400).await;
    assert!(
        over["detail"]
            .as_str()
            .unwrap()
            .contains("Back up /app/identity")
    );
    for (obs, reason) in [
        (json!({"entry_count":20001}), "entry cap"),
        (json!({"unpacked_bytes":268435457}), "size cap"),
    ] {
        let refused = post(EXPORT, body.clone(), obs, 400).await;
        assert!(refused["detail"].as_str().unwrap().contains(reason));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unsafe_manifests_are_refused_even_before_the_export_mode_is_chosen() {
    for tree in [
        json!({"../a":["file",0,0,0,"digest"]}),
        json!({"a":["pipe",0,0,0,""]}),
        json!({"a":["symlink",0,0,0,"../b"]}),
        json!({"a":["hardlink",0,0,0,"missing"]}),
        json!({"a":["symlink",0,0,0,"b"],"a/c":["file",0,0,0,"digest"]}),
    ] {
        let result = post(EXPORT, json!({}), json!({"live":{".proxybase":tree}}), 400).await;
        assert!(result["detail"].as_str().unwrap().contains("unsafe entry"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn verify_distinguishes_an_invalid_file_from_a_bundle_that_will_not_open() {
    for (encoded, reason) in [
        ("%%%", "Bundle is not valid base64"),
        ("YWJj", "That file is not a CashPilotClub backup bundle"),
        ("", "That file is not a CashPilotClub backup bundle"),
    ] {
        let result = post(
            VERIFY,
            json!({"bundle_b64":encoded}),
            json!({"read":"failed"}),
            400,
        )
        .await;
        assert_eq!(result["detail"], reason);
    }
    let bundle = export(json!({})).await;
    let missing = post(VERIFY, json!({"bundle_b64":bundle}), json!({}), 200).await;
    assert_eq!(
        missing,
        json!({"ok":false,"matches":false,"reason":"This bundle needs the passphrase it was created with."})
    );
    let failed = post(VERIFY, spec(bundle.clone()), json!({"opens":false}), 200).await;
    let mut bytes = STANDARD.decode(bundle.as_str().unwrap()).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    let modified = post(VERIFY, spec(json!(STANDARD.encode(bytes))), json!({}), 200).await;
    assert_eq!(modified, failed);
    assert_eq!(failed["ok"], false);
    assert!(failed.get("live_sha256").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn verify_compares_manifests_and_ignores_the_live_fingerprint() {
    let bundle = export(json!({"live":sample(),"state_id":"before"})).await;
    let matches = post(
        VERIFY,
        spec(bundle.clone()),
        json!({"live":sample(),"state_id":"after"}),
        200,
    )
    .await;
    assert_eq!(matches["matches"], true);
    assert_eq!(matches["backup_sha256"], matches["live_sha256"]);
    let mut changed = sample();
    changed[".proxybase"]["sample-b"][4] = json!("changed");
    let stale = post(VERIFY, spec(bundle), json!({"live":changed}), 200).await;
    assert_eq!(stale["ok"], true);
    assert_eq!(stale["matches"], false);
    assert_eq!(stale["backup_sha256"], matches["backup_sha256"]);
    assert_ne!(stale["live_sha256"], matches["live_sha256"]);
    assert!(!stale.to_string().contains("digest-a"));
}

#[tokio::test(flavor = "current_thread")]
async fn recipient_mode_requires_a_matching_shape_and_is_never_a_dashboard_restore() {
    let bundle = post(
        EXPORT,
        json!({"recipient_public_key":"ab".repeat(32)}),
        json!({}),
        200,
    )
    .await["bundle_b64"]
        .clone();
    for key in [json!(null), json!("short"), json!("cd".repeat(32))] {
        let result = post(
            VERIFY,
            json!({"recipient_private_key":key,"bundle_b64":bundle}),
            json!({}),
            200,
        )
        .await;
        assert_eq!(
            result["matches"],
            key.as_str().is_some_and(|s| s.len() == 64)
        );
    }
    let error = post(RESTORE, spec(bundle), json!({"approval":"accepted"}), 400).await;
    assert!(error["detail"].as_str().unwrap().contains("command line"));
}

#[tokio::test(flavor = "current_thread")]
async fn restore_caps_declared_size_before_parsing_and_rejects_non_objects() {
    let max = (65 * 1024 * 1024 * 4 / 3) + 256 * 1024;
    for (size, status) in [(max, 400), (max + 1, 413)] {
        let request = Request::post(RESTORE)
            .header("content-length", size.to_string())
            .body(Body::from("{"))
            .unwrap();
        let result = send(request, json!({}), status).await;
        assert_eq!(
            result["detail"],
            if status == 413 {
                "The restore request is larger than any backup can be"
            } else {
                "Expected a JSON object"
            }
        );
    }
    post(RESTORE, json!([]), json!({}), 400).await;
    for field in ["passphrase", "approval", "bundle_b64"] {
        let mut body = spec(json!("a"));
        body[field] = json!("");
        let result = post(RESTORE, body, json!({}), 400).await;
        assert_eq!(
            result["detail"],
            "A restore needs the file, its passphrase and the approval"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn deploy_and_catalog_failures_precede_file_decoding() {
    for (field, value, status, reason) in [
        ("image", json!(null), 400, "malformed"),
        ("instance", json!(2), 400, "first copy"),
        ("privileged", json!(true), 403, "Privileged"),
        ("resources", json!({"cpu_shares":1}), 400, "cpu_shares"),
        ("image", json!("other"), 403, "catalog's"),
        ("command", json!("other"), 403, "command"),
        ("env", json!({"UNKNOWN":"value"}), 403, "UNKNOWN"),
        (
            "volumes",
            json!({"alt":{"bind":"/other"}}),
            403,
            "mounts /other",
        ),
        ("volumes", json!({}), 400, "does not mount"),
        (
            "volumes",
            json!({"other":{"bind":"/home/proxybase/.proxybase"}}),
            400,
            "does not mount",
        ),
    ] {
        let mut body = spec(json!("!"));
        body[field] = value;
        let result = post(RESTORE, body, json!({}), status).await;
        assert!(
            result["detail"].as_str().unwrap().contains(reason),
            "{result}"
        );
    }
    post(
        "/api/containers/storj/restore",
        spec(json!("!")),
        json!({}),
        409,
    )
    .await;
    let result = post(RESTORE, spec(json!("!")), json!({}), 400).await;
    assert_eq!(result["detail"], "The backup file is not valid base64");
}

#[tokio::test(flavor = "current_thread")]
async fn approval_is_an_external_decision_bound_to_service_and_file_before_opening() {
    let body = spec(json!("YWJj"));
    for obs in [
        json!({}),
        json!({"approval":"used"}),
        json!({"approval":"expired"}),
        json!({"approval":"accepted","approved_sha256":"another"}),
        json!({"approval":"accepted","approved_slug":"other"}),
    ] {
        let result = post(RESTORE, body.clone(), obs, 403).await;
        assert_eq!(result["detail"]["error"], "step_up_rejected");
    }
    let result = post(RESTORE, body, json!({"approval":"accepted"}), 400).await;
    assert_eq!(
        result["detail"],
        "Not a CashPilotClub backup bundle. Nothing was restored."
    );
}

#[tokio::test(flavor = "current_thread")]
async fn restore_checks_opening_service_and_folder_identity_in_order() {
    let other = post(
        "/api/containers/mysterium/backup",
        json!({"passphrase":PLACEHOLDER}),
        json!({}),
        200,
    )
    .await;
    for (opens, reason) in [(false, "Could not decrypt"), (true, "not of proxybase-xyz")] {
        let result = post(
            RESTORE,
            spec(other["bundle_b64"].clone()),
            json!({"approval":"accepted","opens":opens}),
            400,
        )
        .await;
        assert!(result["detail"].as_str().unwrap().contains(reason));
        assert!(result.get("restored").is_none());
    }
    let live = json!({"other":{".":["dir",493,0,0,""]}});
    let bundle = export(json!({"live":live})).await;
    let result = post(
        RESTORE,
        spec(bundle),
        json!({"approval":"accepted","archived":live}),
        400,
    )
    .await;
    assert_eq!(result["restored"], false);
    assert!(result["detail"].as_str().unwrap().contains("holds other"));
}

#[tokio::test(flavor = "current_thread")]
async fn restore_derives_file_count_and_digest_while_accepting_an_extra_directory() {
    let bundle = export(json!({"live":sample()})).await;
    let digest = format!(
        "{:x}",
        Sha256::digest(STANDARD.decode(bundle.as_str().unwrap()).unwrap())
    );
    let mut readback = sample();
    readback[".proxybase"]["extra"] = json!(["dir", 493, 0, 0, ""]);
    let obs = json!({"approval":"accepted","approved_sha256":digest,"archived":sample(),"readback":readback,
        "started":false,"container_id":"cid","restored_state_id":"landed"});
    let result = post(RESTORE, spec(bundle), obs, 200).await;
    assert_eq!(
        result,
        json!({"status":"restored","bundle_sha256":digest,"targets":["/home/proxybase/.proxybase"],
        "files":2,"started":false,"state_id":"landed","container_id":"cid"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn readback_differences_are_sorted_truncated_and_report_the_held_volume() {
    let bundle = export(json!({"live":sample()})).await;
    let readback = json!({".proxybase":{
        ".":["dir",493,1,0,""],"sample-a":["file",384,1000,1000,"changed"],
        "a":["file",384,0,0,"a"],"b":["file",384,0,0,"b"],"z":["file",384,0,0,"z"]
    }});
    let result = post(
        RESTORE,
        spec(bundle),
        json!({"approval":"accepted","archived":sample(),"readback":readback}),
        409,
    )
    .await;
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the folder itself: owner or permissions differ"));
    assert!(detail.contains("alias: missing"));
    assert!(detail.contains("sample-a: different content; and 2 more"));
    assert_eq!(result["left"], json!(["proxybase-data"]));
    assert!(result.get("restored").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn restore_refusals_distinguish_leftovers_from_clean_undo_even_on_outages() {
    let body = spec(export(json!({})).await);
    for (mut obs, status) in [
        (json!({"restore":"unavailable"}), 503),
        (json!({"restore":"busy"}), 409),
        (json!({"existing_volumes":["proxybase-data"]}), 409),
        (json!({"existing_container":"existing"}), 409),
        (json!({"restore":"failed"}), 500),
    ] {
        obs["approval"] = json!("accepted");
        let result = post(RESTORE, body.clone(), obs, status).await;
        assert_eq!(result["restored"], false);
        assert!(result.get("left").is_none());
    }
    let held = post(
        RESTORE,
        body,
        json!({"approval":"accepted","restore":"failed","left":["held"]}),
        500,
    )
    .await;
    assert_eq!(held["left"], json!(["held"]));
    assert!(held.get("restored").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_restore_names_the_containers_its_cleanup_left() {
    let body = spec(export(json!({})).await);
    for (left, detail) in [
        (
            json!(["held"]),
            "The restore failed and was undone. Could not remove the container held: remove it by hand.",
        ),
        (
            json!(["one", "two"]),
            "The restore failed and was undone. Could not remove the containers one, two: remove them by hand.",
        ),
        (json!([]), "The restore failed and was undone."),
    ] {
        let obs = json!({"approval":"accepted","restore":"failed","left":left});
        let result = post(RESTORE, body.clone(), obs, 500).await;
        assert_eq!(result["detail"], detail);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_unreadable_body_is_a_parse_error_not_a_missing_field() {
    for path in [EXPORT, VERIFY] {
        let unreadable = http_body_util::Limited::new(
            http_body_util::Full::new(axum::body::Bytes::from(r#"{"passphrase":"x"}"#)),
            1,
        );
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::new(unreadable))
            .unwrap();
        let result = send(request, json!({}), 400).await;
        assert_eq!(
            result,
            json!({"detail":"There was an error parsing the body"})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_injected_catalog_checks_multiple_volumes_and_counts_files_across_them() {
    let catalog = json!({"targets":{"/var/data/b":"volume-b","/var/data/a":"volume-a"},"image":"example/image:one"});
    let live = json!({"a":{"a1":["file",420,0,0,"digest"]},"b":{"b1":["file",420,0,0,"digest"],"b2":["hardlink",420,0,0,"b1"]}});
    let obs = json!({"catalog":catalog,"live":live,"approval":"accepted"});
    let exported = post(
        "/api/containers/example/backup",
        json!({"passphrase":PLACEHOLDER}),
        obs.clone(),
        200,
    )
    .await;
    let body = json!({"bundle_b64":exported["bundle_b64"],"passphrase":PLACEHOLDER,"approval":"placeholder",
        "image":"example/image:one","volumes":{"volume-a":{"bind":"/var/data/a/"},"volume-b":{"bind":"/var/data/b"}}});
    let restored = post("/api/containers/example/restore", body, obs, 200).await;
    assert_eq!(restored["targets"], json!(["/var/data/a", "/var/data/b"]));
    assert_eq!(restored["files"], 2);
    assert_eq!(restored["started"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_json_is_a_model_error_only_on_export_and_verify() {
    for path in [EXPORT, VERIFY] {
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from("{"))
            .unwrap();
        let result = send(request, json!({}), 422).await;
        assert_eq!(result["detail"][0]["type"], "json_invalid");
        assert_eq!(result["detail"][0]["loc"], json!(["body", 1]));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restore_matches_the_injected_pin_in_both_rollout_directions() {
    let tagged = env!("REPLAY_PROXYBASE_XYZ");
    let (name, digest) = tagged.split_once('@').unwrap();
    let repo = name.rsplit_once(':').unwrap().0;
    let bare = format!("{repo}@{digest}");
    for (pin, request, status) in [
        (tagged, bare.as_str(), 400),
        (&bare, tagged, 400),
        (tagged, &format!("{repo}:wrong@{digest}"), 403),
        (tagged, &format!("{repo}@sha256:{}", "0".repeat(64)), 403),
        (tagged, &format!("other@{digest}"), 403),
    ] {
        let obs = json!({"catalog":{"targets":{"/home/proxybase/.proxybase":"proxybase-data"},
            "image":pin,"command":"proxybase-cli seller start --foreground"}});
        let mut body = spec(json!("!"));
        body["image"] = json!(request);
        let result = post(RESTORE, body, obs, status).await;
        if status == 400 {
            assert_eq!(result["detail"], "The backup file is not valid base64");
        }
    }
}
