use axum::{
    Extension,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const LEGACY: &str = "/api/containers/demo/deploy";
const CHECKED: &str = "/api/containers/demo/deploy-checked";

async fn send(method: &str, path: &str, body: &str, obs: Value, status: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"deployment":obs}))))
        .oneshot(request)
        .await
        .unwrap();
    let received = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        received,
        status,
        "{method} {path} {}",
        String::from_utf8_lossy(&bytes)
    );
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn post(path: &str, spec: Value, obs: Value, status: u16) -> Value {
    send("POST", path, &spec.to_string(), obs, status).await
}

async fn checked(spec: Value, status: u16) -> Value {
    post(CHECKED, spec, json!({}), status).await
}

#[tokio::test(flavor = "current_thread")]
async fn inventory_looks_up_the_requested_slug_and_copy() {
    let obs = json!({"targets":{"demo":{"10":"tenth"},"other":{"1":"first"}}});
    assert_eq!(
        send("GET", CHECKED, "", obs.clone(), 200).await,
        json!({"exists":false,"expected_container":"none"})
    );
    assert_eq!(
        send("GET", &format!("{CHECKED}?instance=10"), "", obs, 200).await,
        json!({"exists":true,"expected_container":"tenth"})
    );
    for method in ["GET", "POST"] {
        let error = send(
            method,
            CHECKED,
            r#"{"image":"a"}"#,
            json!({"lookup_failed":true}),
            503,
        )
        .await;
        assert_eq!(
            error,
            json!({"detail":"Could not look up the deploy container in Docker."})
        );
    }
    send("HEAD", CHECKED, "", json!({}), 405).await;
    send("GET", LEGACY, "", json!({}), 405).await;
}

#[tokio::test(flavor = "current_thread")]
async fn instance_type_errors_are_distinct_from_range_errors() {
    for n in [0, 11] {
        let expected = json!({"detail":"instance must be between 1 and 10"});
        assert_eq!(
            send(
                "GET",
                &format!("{CHECKED}?instance={n}"),
                "",
                json!({"lookup_failed":true}),
                400
            )
            .await,
            expected
        );
        assert_eq!(
            checked(json!({"image":"a","instance":n}), 400).await,
            expected
        );
    }
    let error = send(
        "GET",
        &format!("{CHECKED}?instance=bad"),
        "",
        json!({}),
        422,
    )
    .await;
    assert_eq!(
        error["detail"][0],
        json!({"loc":["query","instance"],"type":"int_parsing","input":"bad","msg":"Input should be a valid integer, unable to parse string as an integer"})
    );
    assert_eq!(
        checked(json!({"image":"a","instance":1.5}), 422).await["detail"][0]["type"],
        "int_from_float"
    );
    checked(json!({"image":"a","instance":"10.0"}), 200).await;
}

#[tokio::test(flavor = "current_thread")]
async fn creates_and_replacements_compare_ids_on_both_paths() {
    for path in [LEGACY, CHECKED] {
        assert_eq!(
            post(path, json!({"image":"a"}), json!({}), 200).await,
            json!({"status":"deployed","container_id":"dry-run"})
        );
        let obs = json!({"targets":{"demo":{"1":"first"}},"outcome":{"container_id":"second"}});
        let result = post(
            path,
            json!({"image":"a","expected_container":"first"}),
            obs.clone(),
            200,
        )
        .await;
        assert_eq!(result, json!({"status":"deployed","container_id":"second"}));
        for expected in ["none", "", "stale"] {
            let conflict = post(
                path,
                json!({"image":"a","expected_container":expected}),
                obs.clone(),
                409,
            )
            .await;
            assert_eq!(conflict["detail"]["error"], "deploy_target_changed");
            assert_eq!(conflict["detail"]["current_container"], "first");
        }
        let changed = post(
            path,
            json!({"image":"a","expected_container":"first"}),
            json!({"targets":{"demo":{"1":"first"}},"rechecked_target":"none"}),
            409,
        )
        .await;
        assert_eq!(changed["detail"]["current_container"], "none");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_wording_depends_on_field_presence_and_release_version() {
    let mut obs = json!({"targets":{"demo":{"1":"old"}},"version":"3.0.0"});
    let err = post(LEGACY, json!({"image":"a"}), obs.clone(), 409).await;
    assert_eq!(
        err["detail"],
        "This worker runs CashPilotClub v3.0.0 and replaces an existing container only when the UI confirms which container it replaces, and this UI is too old to do that. Update the UI, then redeploy. Nothing was changed."
    );
    obs["version"] = json!("latest");
    assert!(
        post(LEGACY, json!({"image":"a"}), obs.clone(), 409).await["detail"]
            .as_str()
            .unwrap()
            .starts_with("This worker runs a newer CashPilotClub")
    );
    assert_eq!(
        post(CHECKED, json!({"image":"a"}), obs.clone(), 409).await["detail"]["error"],
        "deploy_target_changed"
    );
    for path in [LEGACY, CHECKED] {
        let desktop = post(
            path,
            json!({"image":"a","replace_existing":true}),
            obs.clone(),
            409,
        )
        .await;
        assert_eq!(
            desktop,
            json!({"detail":{"error":"replace_existing","message":"Update CashPilot-Desktop to confirm the exact container before replacing it.","current_container":"old"}})
        );
        assert_eq!(
            post(
                path,
                json!({"image":"a","expected_container":"stale","replace_existing":true}),
                obs.clone(),
                409
            )
            .await["detail"]["error"],
            "deploy_target_changed"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_missing_and_strict_fields_follow_the_validation_envelope() {
    assert_eq!(
        send("POST", LEGACY, "", json!({}), 422).await,
        json!({"detail":[{"type":"missing","loc":["body"],"msg":"Field required"}]})
    );
    assert_eq!(
        send("POST", LEGACY, "{", json!({}), 422).await,
        json!({"detail":[{"type":"json_invalid","loc":["body",1],"msg":"JSON decode error"}]})
    );
    assert_eq!(
        checked(json!({}), 422).await,
        json!({"detail":[{"type":"missing","loc":["body","image"],"msg":"Field required","input":{}}]})
    );
    for raw in [json!(1), json!("true"), Value::Null] {
        let error = checked(json!({"image":"a","replace_existing":raw}), 422).await;
        assert_eq!(error["detail"][0]["type"], "bool_type");
    }
    let errors = post(
        LEGACY,
        json!({"image":3,"settle_seconds":601,"env":{"DEMO":7}}),
        json!({}),
        422,
    )
    .await;
    assert_eq!(errors["detail"].as_array().unwrap().len(), 3);
    for error in errors["detail"].as_array().unwrap() {
        assert!(error.get("input").is_none() && error.get("ctx").is_none());
    }
    for (field, value) in [
        ("labels", json!({"k":9})),
        ("devices", json!([0])),
        ("moved_mounts", Value::Null),
        ("volumes", json!({"a":"x"})),
        ("expected_container", Value::Null),
        ("resources", json!(false)),
        ("command", json!([])),
    ] {
        let error = checked(json!({"image":"a",(field):value}), 422).await;
        assert_eq!(error["detail"][0]["loc"][1], field);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn published_ports_accept_pairs_and_count_keys() {
    checked(
        json!({"image":"a","ports":{"p":5,"q":["example",6],"r":[["first",7],["second",8]]}}),
        200,
    )
    .await;
    let error = checked(json!({"image":"a","ports":{"p":"wrong"}}), 422).await;
    assert_eq!(error["detail"].as_array().unwrap().len(), 3);
    assert_eq!(
        error["detail"][0]["loc"],
        json!(["body", "ports", "p", "int"])
    );
    let mut ports = json!({});
    for i in 0..1024 {
        ports[i.to_string()] = json!(i);
    }
    checked(json!({"image":"a","ports":ports}), 200).await;
    ports["extra"] = json!(4);
    assert_eq!(
        checked(json!({"image":"a","ports":ports,"instance":2}), 400).await["detail"],
        "At most 1024 ports can be published"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn settle_and_digest_validation_then_image_check() {
    let digest = format!("sha256:{}", "a".repeat(64));
    for n in [-1, 601] {
        let error = checked(json!({"image":"a","settle_seconds":n}), 422).await;
        assert_eq!(
            error["detail"][0]["ctx"],
            if n < 0 {
                json!({"ge":0})
            } else {
                json!({"le":600})
            }
        );
    }
    for digest in ["sha256:abc".to_owned(), digest.to_uppercase()] {
        assert_eq!(
            checked(json!({"image":"a","expect_image":digest}), 422).await["detail"][0]["type"],
            "string_pattern_mismatch"
        );
    }
    let obs = json!({"pulled_image":"different"});
    post(
        CHECKED,
        json!({"image":"a","settle_seconds":0,"expect_image":digest}),
        obs.clone(),
        200,
    )
    .await;
    let expired = post(
        CHECKED,
        json!({"image":"a","settle_seconds":600,"expect_image":digest}),
        obs,
        409,
    )
    .await;
    assert_eq!(
        expired["detail"],
        "The tag a moved to another build after the check. Nothing changed; the next check tries it."
    );
    let stopped = post(
        CHECKED,
        json!({"image":"a","settle_seconds":1,"expected_container":"old"}),
        json!({"targets":{"demo":{"1":"old"}},"running":false}),
        409,
    )
    .await;
    assert!(stopped["detail"].as_str().unwrap().contains("was stopped"));
}

#[tokio::test(flavor = "current_thread")]
async fn resources_use_inclusive_bounds_and_docker_size_syntax() {
    for (oom, cpu) in [(-1000, 2), (1000, 262144)] {
        checked(json!({"image":"a","resources":{"mem_limit":"768M","mem_reservation":"2g","oom_score_adj":oom,"cpu_shares":cpu}}),200).await;
    }
    for (key, value) in [
        ("mem_limit", json!("1.5g")),
        ("mem_reservation", json!("2gb")),
        ("oom_score_adj", json!(-1001)),
        ("oom_score_adj", json!(1001)),
        ("cpu_shares", json!(1)),
        ("cpu_shares", json!(262145)),
    ] {
        let result = checked(json!({"image":"a","resources":{(key):value}}), 400).await;
        assert!(
            result["detail"]
                .as_str()
                .unwrap()
                .starts_with(&format!("Invalid {key} '"))
        );
    }
    assert_eq!(
        checked(
            json!({"image":"a","resources":{"cpu_shares":"invalid"}}),
            422
        )
        .await["detail"][0]["loc"],
        json!(["body", "resources", "cpu_shares"])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_and_gpu_decisions_precede_instance_and_resource_checks() {
    let spec = json!({"image":"a","runtime":"other","instance":0});
    post(CHECKED, spec.clone(), json!({"runtimes":null}), 503).await;
    assert_eq!(
        post(CHECKED, spec, json!({"runtimes":["z","a"]}), 400).await["detail"],
        "This host's Docker daemon does not provide a 'other' runtime. Available: ['a', 'z']."
    );
    checked(
        json!({"image":"a","runtime":"runc","runtime_choice":"gvisor"}),
        200,
    )
    .await;
    checked(json!({"image":"a","runtime_choice":"unknown"}), 400).await;
    let error = checked(
        json!({"image":"a","env":{"nvidia_Z":"a","NVIDIA_A":"b"},"instance":0}),
        403,
    )
    .await;
    assert_eq!(
        error["detail"],
        "CashPilot sets the NVIDIA_ variables itself; refused: NVIDIA_A, nvidia_Z"
    );
    assert_eq!(
        post(
            CHECKED,
            json!({"image":"a","resources":{"cpu_shares":0}}),
            json!({"gpu":{"granted":true,"missing":"No matching GPU."}}),
            409
        )
        .await["detail"],
        "No matching GPU. Nothing was deployed."
    );
}

#[tokio::test(flavor = "current_thread")]
async fn additional_copies_need_separate_volumes_and_no_ports() {
    let obs =
        json!({"catalog":{"demo":{"docker":{"volume_per_copy":true,"volumes":["data:/app"]}}}});
    for source in ["data", "data-1", "data-2"] {
        post(
            CHECKED,
            json!({"image":"a","volumes":{(source):{"bind":"/app/"}},"instance":2}),
            obs.clone(),
            if source == "data-2" { 200 } else { 400 },
        )
        .await;
    }
    checked(json!({"image":"a","ports":{"p":5},"instance":2}), 400).await;
    let obs = json!({"catalog":{"demo":{"device_link":{"id_env":"ID"}}},"targets":{"demo":{"2":"prior"}}});
    post(CHECKED, json!({"image":"a","instance":2}), obs.clone(), 400).await;
    post(
        CHECKED,
        json!({"image":"a","instance":2,"expected_container":"prior"}),
        obs,
        200,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn catalog_scopes_capabilities_devices_network_and_pinned_images() {
    let obs = json!({"catalog":{"demo":{"docker":{"cap_add":["DEMO"],"devices":["/dev/net/tun"],"network_mode":"host","fence_gated":true,"image":"pinned","image_by_arch":{"arm":"other"}}}}});
    post(
        CHECKED,
        json!({"image":"other","devices":["/dev/net/tun"],"cap_add":["demo"]}),
        obs.clone(),
        200,
    )
    .await;
    for (body, reason) in [
        (
            json!({"image":"pinned","privileged":"yes"}),
            "Privileged containers are not allowed",
        ),
        (
            json!({"image":"pinned","cap_add":["b","A","B"]}),
            "Blocked capabilities: A, B",
        ),
        (
            json!({"image":"pinned","devices":["/dev/sample"]}),
            "Blocked devices: /dev/sample",
        ),
        (
            json!({"image":"pinned","network_mode":"host"}),
            "'demo' runs only on the fenced bridge",
        ),
        (
            json!({"image":"wrong"}),
            "'demo' runs only the image this worker's catalog pins",
        ),
    ] {
        assert_eq!(
            post(CHECKED, body, obs.clone(), 403).await["detail"],
            reason
        );
    }
    checked(json!({"image":"a","network_mode":"host"}), 403).await;
    checked(json!({"image":"a","network_mode":"default"}), 403).await;
}

#[tokio::test(flavor = "current_thread")]
async fn serial_device_requires_the_catalog_and_matching_single_receiver() {
    let obs = json!({"catalog":{"demo":{"docker":{"serial_devices":true}}}});
    let mut spec = json!({"image":"a","env":{"SERIAL_DEVICE":"/dev/ttyUSB9"},"devices":["/dev/ttyUSB9:/dev/ttyUSB9:rw"]});
    post(CHECKED, spec.clone(), obs.clone(), 200).await;
    checked(spec.clone(), 403).await;
    spec["instance"] = json!(2);
    post(CHECKED, spec.clone(), obs.clone(), 400).await;
    spec["instance"] = json!(1);
    spec["devices"] = json!([]);
    assert_eq!(
        post(CHECKED, spec, obs, 403).await["detail"],
        "Blocked devices: - (SERIAL_DEVICE=/dev/ttyUSB9)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn volume_rules_use_injected_path_observations_and_component_boundaries() {
    let obs = json!({"allowed_volume_roots":["/mnt/team/demo"],"compose_dir":"/storage/project","realpaths":{"/storage/alias":"/data"},"bind_refusals":{"/storage/test":"not listed"}});
    for (source, status) in [
        ("named", 200),
        ("/storage/sample", 200),
        ("/mnt/team/demo/data", 200),
        ("/mnt/team/demos", 403),
        ("/storage/alias", 403),
        ("/storage/test", 403),
        ("/storage/project/sample", 403),
        ("/storage", 403),
        ("/data", 403),
        ("cashpilot-docker-api-owned", 403),
    ] {
        post(
            CHECKED,
            json!({"image":"a","volumes":{(source):{"bind":"/app"}}}),
            obs.clone(),
            status,
        )
        .await;
    }
    assert_eq!(
        checked(json!({"image":"a","volumes":{"/mnt/team/demo":{}}}), 403).await["detail"],
        "Volume mount '/mnt/team/demo' is blocked. To allow it, add the path to CASHPILOT_ALLOWED_VOLUME_ROOTS on this worker and restart it"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn approval_decisions_follow_spec_checks_and_precede_target_checks() {
    let mut obs = json!({"critical_deviations":["image"],"checks":{"approval":{"reason":"Example refusal"}},"lookup_failed":true});
    assert_eq!(
        post(
            CHECKED,
            json!({"image":"a","privileged":true}),
            obs.clone(),
            403
        )
        .await["detail"],
        "Privileged containers are not allowed"
    );
    assert_eq!(
        post(CHECKED, json!({"image":"a"}), obs.clone(), 403).await["detail"]["error"],
        "step_up_required"
    );
    let spec = json!({"image":"a","approval":"synthetic"});
    assert_eq!(
        post(CHECKED, spec.clone(), obs.clone(), 403).await["detail"],
        json!({"error":"step_up_rejected","message":"Example refusal. Nothing was deployed."})
    );
    obs["checks"]["approval"]["accepted"] = json!(true);
    post(CHECKED, spec, obs, 503).await;
}

#[tokio::test(flavor = "current_thread")]
async fn leaving_a_route_needs_an_accepted_check_and_no_remaining_copy() {
    let mut obs = json!({"routed":true,"checks":{"route_approval":{"accepted":true}}});
    assert_eq!(
        post(CHECKED, json!({"image":"a"}), obs.clone(), 403).await["detail"]["error"],
        "route_locked"
    );
    let spec = json!({"image":"a","route_approval":"synthetic"});
    post(CHECKED, spec.clone(), obs.clone(), 200).await;
    obs["routed_copy"] = json!({"proxy_id":7,"name":"copy"});
    assert_eq!(
        post(CHECKED, spec.clone(), obs.clone(), 409).await["detail"],
        "demo still runs through proxy 7 on this worker (copy). Remove that copy first, then deploy it direct; nothing changed"
    );
    obs["route_lookup_error"] = json!("offline");
    post(CHECKED, spec, obs, 503).await;
}

#[tokio::test(flavor = "current_thread")]
async fn success_selects_only_the_worker_response_fields() {
    let obs = json!({"targets":{"demo":{"1":"old"}},"outcome":{
        "container_id":"new","identity_digest":"synthetic","ignored":true,
        "image_update":{"old_image":"a","new_image":"b","ignored":true},
        "kept_mounts":[{"target":"/app","kept":"previous","requested":"next","ignored":true}]
    }});
    let result = post(
        CHECKED,
        json!({"image":"a","settle_seconds":5,"expected_container":"old"}),
        obs,
        200,
    )
    .await;
    assert_eq!(
        result,
        json!({"status":"deployed","container_id":"new","replaced_identity_digest":"synthetic","image_update":{"old_image":"a","new_image":"b","old_kept":""},"kept_mounts":[{"target":"/app","kept":"previous","requested":"next"}]})
    );
    let empty = post(
        LEGACY,
        json!({"image":"a"}),
        json!({"outcome":{"identity_digest":"","kept_mounts":[],"image_update":{}}}),
        200,
    )
    .await;
    assert_eq!(empty, json!({"status":"deployed","container_id":"dry-run"}));
}

#[tokio::test(flavor = "current_thread")]
async fn rollback_code_distinguishes_restoration_and_verification() {
    for (restored, verified, code) in [
        (true, true, "image_update_rolled_back"),
        (true, false, "image_update_unverified"),
        (false, true, "image_update_restore_failed"),
        (false, false, "image_update_restore_failed_unverified"),
    ] {
        let obs = json!({"outcome":{"kind":"image_update_failed","message":"see https://example.invalid/demo?item=1","restored":restored,"verified":verified}});
        let error = post(CHECKED, json!({"image":"a","settle_seconds":5}), obs, 409).await;
        assert_eq!(
            error,
            json!({"detail":{"error":code,"message":"see https://example.invalid/demo?<redacted>"}})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dry_run_failures_keep_their_individual_http_shapes() {
    for (outcome, status, detail) in [
        (
            json!({"kind":"critical_mount","message":"held"}),
            403,
            json!({"error":"critical_volume_mount","message":"held"}),
        ),
        (
            json!({"kind":"route","code":"route_unknown","message":"unreadable"}),
            403,
            json!({"error":"route_unknown","message":"unreadable"}),
        ),
        (
            json!({"kind":"runtime","message":"offline","status_code":503}),
            503,
            json!("offline"),
        ),
        (
            json!({"kind":"network","message":"unavailable"}),
            409,
            json!("unavailable"),
        ),
        (
            json!({"kind":"api_error","proxy_refusal":"policy","explanation":"fallback"}),
            403,
            json!("policy"),
        ),
        (
            json!({"kind":"api_error","explanation":"  port\n  busy  "}),
            409,
            json!("Docker refused the container: port busy"),
        ),
        (
            json!({"kind":"unexpected","message":"internal detail"}),
            500,
            json!("Container deployment failed"),
        ),
    ] {
        let error = post(
            LEGACY,
            json!({"image":"a"}),
            json!({"outcome":outcome}),
            status,
        )
        .await;
        assert_eq!(error, json!({"detail":detail}));
    }
    let obs = json!({"outcome":{"kind":"api_error","message":"é".repeat(301)}});
    let error = post(CHECKED, json!({"image":"a"}), obs, 409).await;
    assert_eq!(
        error["detail"],
        format!("Docker refused the container: {}", "é".repeat(300))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn diagnostics_redact_a_query_from_the_scheme_on() {
    for (message, shown) in [
        (
            "ref#1=https://example.invalid/demo?item=1",
            "ref#1=https://example.invalid/demo?<redacted>",
        ),
        (
            "see 'HTTPS://example.invalid/a?b=1' now",
            "see 'HTTPS://example.invalid/a?<redacted>' now",
        ),
        (
            "https://example.invalid/a#frag?b=1",
            "https://example.invalid/a#frag?b=1",
        ),
        (
            "https://example.invalid/a#x=http://example.invalid/b?c=1",
            "https://example.invalid/a#x=http://example.invalid/b?<redacted>",
        ),
    ] {
        let obs = json!({"outcome":{"kind":"runtime","message":message,"status_code":503}});
        let error = post(LEGACY, json!({"image":"a"}), obs, 503).await;
        assert_eq!(error, json!({"detail":shown}), "{message}");
    }
}
