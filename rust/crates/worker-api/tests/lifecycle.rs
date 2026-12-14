use axum::{
    Extension,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(method: &str, suffix: &str, input: &Value, status: u16) -> Value {
    let path = format!("/api/containers/demo{suffix}");
    let response = routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"lifecycle":input}))))
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path.as_str())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let actual = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 2 << 20).await.unwrap();
    assert_eq!(actual, status, "{method} {path}: {bytes:?}");
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn lifecycle_actions_select_the_requested_copy_and_status() {
    for (path, status) in [
        ("/start", "started"),
        ("/stop", "stopped"),
        ("/restart", "restarted"),
    ] {
        let expected = json!({"status":status});
        assert_eq!(call("POST", path, &json!({}), 200).await, expected);
        let copies = json!({"copies":[{"instance":10}]});
        assert_eq!(
            call("POST", &format!("{path}?instance=10"), &copies, 200).await,
            expected
        );
        assert_eq!(
            call("POST", path, &copies, 404).await,
            json!({"detail":"Container for demo not found"})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn instance_bounds_precede_operation_and_filter_errors() {
    let unavailable = json!({"failure":{"kind":"runtime","message":"offline"}});
    for (method, suffix) in [
        ("POST", "/stop?instance=0"),
        ("POST", "/restart?instance=-1"),
        ("POST", "/start?instance=11"),
        ("DELETE", "/instances/11"),
        ("GET", "/logs?instance=0&match=(&since_hours=1"),
    ] {
        assert_eq!(
            call(method, suffix, &unavailable, 400).await,
            json!({"detail":"instance must be between 1 and 10"})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_scalar_inputs_use_the_fastapi_validation_envelope() {
    let empty = json!({});
    let path = call("DELETE", "/instances/abc", &empty, 422).await;
    assert_eq!(
        path["detail"],
        json!([{"type":"int_parsing","loc":["path","instance"],
        "msg":"Input should be a valid integer, unable to parse string as an integer","input":"abc"}])
    );
    let log = call(
        "GET",
        "/logs?lines=xyz&instance=oops&since_hours=x",
        &empty,
        422,
    )
    .await;
    assert_eq!(log["detail"][0]["loc"], json!(["query", "lines"]));
    assert_eq!(log["detail"][1]["loc"], json!(["query", "instance"]));
    assert_eq!(log["detail"][2]["type"], "float_parsing");
    let remove = call("DELETE", "?delete_volumes=sometimes", &empty, 422).await;
    assert_eq!(remove["detail"][0]["type"], "bool_parsing");
}

#[tokio::test(flavor = "current_thread")]
async fn stop_does_not_require_the_start_route_or_a_completed_restore() {
    let route = json!({"error":"route_locked","message":"Route unavailable"});
    let mut input = json!({"copies":[{"route_refused":route}]});
    for path in ["/start", "/restart"] {
        assert_eq!(
            call("POST", path, &input, 403).await,
            json!({"detail":route})
        );
    }
    input["restore_unfinished"] = json!(true);
    assert_eq!(
        call("POST", "/stop", &input, 200).await,
        json!({"status":"stopped"})
    );
    for path in ["/start", "/restart"] {
        assert!(
            call("POST", path, &input, 409).await["detail"]
                .as_str()
                .unwrap()
                .contains("half-written")
        );
    }
    for path in ["/stop", "/restart"] {
        call("POST", path, &json!({"route_busy":true}), 409).await;
    }
    call("POST", "/start", &json!({"route_busy":true}), 200).await;
    call("POST", "/start", &json!({"removing":true}), 409).await;
    call("POST", "/restart", &json!({"restoring":true}), 409).await;
    call("POST", "/start", &json!({"record_unreadable":true}), 503).await;
}

#[tokio::test(flavor = "current_thread")]
async fn operation_failures_map_to_the_status_of_each_handler() {
    for (method, path, conflict) in [
        ("POST", "/start", 409),
        ("POST", "/stop", 409),
        ("POST", "/restart", 409),
        ("DELETE", "", 409),
        ("DELETE", "/instances/2", 503),
        ("GET", "/logs", 503),
    ] {
        for (kind, status) in [
            ("value", 404),
            ("runtime", 503),
            ("container_runtime", conflict),
        ] {
            let input = json!({"failure":{"kind":kind,"status":409,"message":"synthetic failure"}});
            assert_eq!(
                call(method, path, &input, status).await,
                json!({"detail":"synthetic failure"})
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn only_a_missing_extra_copy_carries_the_copy_not_found_code() {
    let input = json!({});
    assert_eq!(
        call("DELETE", "/instances/1", &input, 404).await,
        json!({"detail":"The first instance is removed with the service, not on its own"})
    );
    assert_eq!(
        call("DELETE", "/instances/2", &input, 404).await,
        json!({"detail":{"error":"copy_not_found","message":"Instance 2 of demo not found"}})
    );
    assert_eq!(
        call(
            "DELETE",
            "/instances/10",
            &json!({"copies":[{"instance":10}]}),
            200
        )
        .await,
        json!({"status":"removed","container":"cashpilot-demo-10"})
    );
}

fn extra_copy() -> Value {
    json!({"copies":[{},{"instance":2,"identity_digest":"sample","volumes":[
        {"name":"data"},{"name":"data-2"},{"name":"cache-2","failed":true},{"name":"other-2"}
    ]}],"copy_volume_sources":["data","cache"]})
}

#[tokio::test(flavor = "current_thread")]
async fn scale_down_deletes_only_owned_volumes_and_keeps_the_identity_digest() {
    assert_eq!(
        call("DELETE", "/instances/2", &extra_copy(), 200).await,
        json!({
            "status":"removed","container":"cashpilot-demo-2","identity_digest":"sample",
            "deleted_volumes":["data-2"],"failed_volumes":["cache-2"]
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn whole_service_removal_only_deletes_copy_volumes_when_requested() {
    let mut input = extra_copy();
    assert_eq!(
        call("DELETE", "", &input, 200).await,
        json!({
            "status":"removed","container":"cashpilot-demo","extra_instances":["cashpilot-demo-2"],
            "identity_digests":{"2":"sample"},"deleted_volumes":[],"failed_volumes":[],
            "replaced_volumes":[],"unverified_volumes":[],"unread_volumes":[]
        })
    );
    input["digests_unavailable"] = json!(true);
    let result = call("DELETE", "?delete_volumes=YES", &input, 200).await;
    assert!(result.get("identity_digests").is_none());
    assert_eq!(result["deleted_volumes"], json!(["data-2"]));
    assert_eq!(result["failed_volumes"], json!(["cache-2"]));
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_primary_allows_only_a_plain_cleanup_retry() {
    let mut input = json!({"copies":[]});
    call("DELETE", "", &input, 404).await;
    input["proxied"] = json!(["proxy-demo"]);
    assert_eq!(
        call("DELETE", "", &input, 200).await,
        json!({"status":"removed","proxied":["proxy-demo"],"deleted_volumes":[],"failed_volumes":[]})
    );
    call("DELETE", "?delete_volumes=true", &input, 404).await;
    input["proxy_error"] = json!("copy stop failed");
    assert_eq!(
        call("DELETE", "", &input, 503).await,
        json!({"detail":"copy stop failed"})
    );
    let extra = json!({"copies":[{"instance":2}]});
    assert_eq!(
        call("DELETE", "", &extra, 200).await["extra_instances"],
        json!(["cashpilot-demo-2"])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_cleanup_tracks_deploys_that_finished_mid_removal() {
    let mut input = json!({
        "deploying_before":[12,4],"deploying_after":[4,2],
        "starts_before":{"7":1,"9":3},"starts_after":{"7":2,"9":3,"10":1},
        "proxied":["gone"]
    });
    let result = call("DELETE", "", &input, 200).await;
    assert_eq!(result["proxied"], json!(["gone"]));
    assert_eq!(
        result["proxied_error"],
        "A deploy of demo through proxy 2, 4, 7, 10, 12 ran during this removal on this worker"
    );
    input["copies"] = json!([]);
    assert_eq!(
        call("DELETE", "", &input, 503).await["detail"],
        result["proxied_error"]
    );
    input["copies"] = json!([{}]);
    input["proxy_error"] = json!(format!(
        "https://sample@example.invalid/{}",
        "x".repeat(310)
    ));
    let result = call("DELETE", "", &input, 200).await;
    assert!(result.get("proxied").is_none());
    let message = result["proxied_error"].as_str().unwrap();
    assert!(message.starts_with("https://example.invalid/"));
    assert_eq!(message.len(), 300);
}

const OVERRIDE: &str = "?delete_volumes=true&allow_delete_critical=true";
fn critical() -> Value {
    json!({"copies":[{"volumes":[
        {"name":"z","target":"/data/","created":"v1"},
        {"name":"a","target":"/other","created":"v2"},
        {"name":"tmp","target":"/tmp","failed":true}
    ]}],"critical_targets":{"/data":"records","/other/":"data"}})
}

#[tokio::test(flavor = "current_thread")]
async fn review_normalizes_mounts_and_binds_a_sorted_volume_set() {
    let input = critical();
    call("DELETE", "?allow_delete_critical=1", &input, 200).await;
    let result = call("DELETE", "?delete_volumes=true", &input, 409).await;
    assert_eq!(
        result["detail"],
        json!({
            "error":"critical_volume","message":"Refusing to delete critical volume(s) for demo: /data, /other",
            "critical_set":"a@v2,z@v1",
            "blocked":[{"volume":"z","target":"/data","holds":"records"},{"volume":"a","target":"/other","holds":"data"}],
            "hint":"Nothing was removed. Back up the listed volumes first. To proceed anyway, repeat the request with allow_delete_critical=true."
        })
    );
    let rejected = call("DELETE", OVERRIDE, &input, 403).await;
    assert_eq!(rejected["detail"]["error"], "step_up_rejected");
    assert_eq!(
        call(
            "DELETE",
            OVERRIDE,
            &json!({"approval_error":"Denied","restoring":true}),
            403
        )
        .await["detail"]["message"],
        "Denied. Nothing was removed."
    );
}

#[tokio::test(flavor = "current_thread")]
async fn approval_requires_the_exact_live_set_and_rechecks_after_removal() {
    let mut input = critical();
    input["approved"] = json!(true);
    let path = format!("{OVERRIDE}&critical_set=a%40v2%2Cz%40v1");
    call("DELETE", OVERRIDE, &input, 409).await;
    let changed = call(
        "DELETE",
        &format!("{OVERRIDE}&critical_set=old"),
        &input,
        409,
    )
    .await;
    assert!(
        changed["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("changed since")
    );
    let result = call("DELETE", &path, &input, 200).await;
    assert_eq!(result["deleted_volumes"], json!(["z", "a"]));
    assert_eq!(result["failed_volumes"], json!(["tmp"]));
    input["copies"][0]["volumes"][1]["final_created"] = json!("v3");
    let result = call("DELETE", &path, &input, 200).await;
    assert_eq!(result["failed_volumes"], json!(["a", "tmp"]));
    assert_eq!(result["replaced_volumes"], json!(["a"]));
    call("DELETE", &path, &json!({"approved":true}), 409).await;
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_catalog_and_young_volumes_fail_closed() {
    let mut input = json!({"approved":true,"copies":[{"volumes":[{"name":"v","target":"/data","created":"time","age_seconds":1.99}]}]});
    let result = call("DELETE", "?delete_volumes=on", &input, 409).await;
    assert_eq!(result["detail"]["critical_set"], "v@?");
    assert!(
        result["detail"]["blocked"][0]["holds"]
            .as_str()
            .unwrap()
            .contains("not in the catalog")
    );
    call(
        "DELETE",
        &format!("{OVERRIDE}&critical_set=v@%3F"),
        &input,
        409,
    )
    .await;
    input["copies"][0]["volumes"][0]["age_seconds"] = json!(2);
    call(
        "DELETE",
        &format!("{OVERRIDE}&critical_set=v@time"),
        &input,
        200,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn unfinished_restore_conflicts_are_distinct_from_busy_and_unreadable_state() {
    let path = "?only_if_restore_unfinished=true&delete_volumes=true";
    assert_eq!(
        call("DELETE", path, &json!({}), 409).await["detail"]["error"],
        "restore_cleared"
    );
    assert_eq!(
        call("DELETE", "", &json!({"restore_unfinished":true}), 409).await["detail"]["error"],
        "restore_unfinished"
    );
    for key in ["restoring", "operating", "deploying"] {
        let result = call("DELETE", "", &json!({(key):true}), 409).await;
        assert!(result["detail"].is_string());
    }
    call("DELETE", "", &json!({"record_unreadable":true}), 503).await;
    let replaced =
        json!({"restore_unfinished":true,"copies":[{"volumes":[{"name":"v","replaced":true}]}]});
    assert_eq!(
        call("DELETE", path, &replaced, 409).await["detail"]["error"],
        "restore_cleared"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_partial_restore_without_a_primary_still_requires_review() {
    let input = json!({"copies":[],"restore_unfinished":true,"approved":true,
        "restore_volumes":[{"name":"data","created":"old"},{"name":"gone","replaced":true},
            {"name":"unknown","unverified":true},{"name":"unread","unread":true}]});
    let review = call("DELETE", "?delete_volumes=1", &input, 409).await;
    assert_eq!(review["detail"]["critical_set"], "data@old");
    let path = format!("{OVERRIDE}&only_if_restore_unfinished=1&critical_set=data@old");
    let result = call("DELETE", &path, &input, 200).await;
    assert_eq!(result["container"], "cashpilot-demo.restore");
    assert_eq!(result["deleted_volumes"], json!(["data"]));
    assert_eq!(result["replaced_volumes"], json!(["gone"]));
    assert_eq!(result["unverified_volumes"], json!(["unknown"]));
    assert_eq!(result["unread_volumes"], json!(["unread"]));
}

#[tokio::test(flavor = "current_thread")]
async fn log_tail_ignores_incomplete_filters_and_preserves_newlines() {
    let input = json!({"copies":[{"instance":2,"logs":[{"text":"one\ntwo\nthree\n"}]}]});
    for extra in [
        "",
        "&since_hours=1",
        "&match=(&since_hours=0",
        "&match=(&since_hours=-1",
    ] {
        let path = format!("/logs?instance=2&lines=2{extra}");
        assert_eq!(
            call("GET", &path, &input, 200).await,
            json!({"logs":"two\nthree\n"})
        );
    }
    call("GET", "/logs", &input, 404).await;
    call("HEAD", "/logs", &input, 405).await;
}

#[tokio::test(flavor = "current_thread")]
async fn windowed_logs_join_chunks_then_select_the_last_matches() {
    let input = json!({"copies":[{"logs":[
        {"age_hours":24.01,"text":"error 0\n"},
        {"age_hours":24,"text":"ERROR 1\n"},
        {"age_hours":0.5,"text":"warn\nerr"},
        {"age_hours":0.5,"text":"or 2\nerror X\nError 3"}
    ]}]});
    let pattern = "/logs?match=(%3Fi)%5Eerror%20%5B0-9%5D%24";
    for (params, expected) in [
        ("since_hours=48", "ERROR 1\nerror 2\nError 3"),
        ("since_hours=0.5", "error 2\nError 3"),
        ("since_hours=1&lines=1", "Error 3"),
        ("since_hours=2&lines=0", ""),
        ("since_hours=0.49", ""),
    ] {
        assert_eq!(
            call("GET", &format!("{pattern}&{params}"), &input, 200).await,
            json!({"logs":expected,"filtered":true})
        );
    }
    assert_eq!(
        call("GET", "/logs?match=.&since_hours=1&lines=-1", &input, 404).await["detail"],
        "maxlen must be non-negative"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn log_line_limits_apply_to_plain_and_windowed_reads() {
    let input = json!({"copies":[{"logs":[{"text":"abc\n".repeat(1002)}]}]});
    for (path, count) in [
        ("/logs", 50),
        ("/logs?lines=0", 0),
        ("/logs?lines=5000", 1000),
        ("/logs?match=abc&since_hours=1&lines=5000", 1000),
        ("/logs?match=abc&since_hours=1", 50),
    ] {
        let result = call("GET", path, &input, 200).await;
        assert_eq!(result["logs"].as_str().unwrap().lines().count(), count);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn regex_validation_counts_characters_and_precedes_log_lookup() {
    let prefix = "/logs?since_hours=1&match=";
    let empty = json!({"copies":[]});
    assert_eq!(
        call("GET", &format!("{prefix}("), &empty, 400).await["detail"],
        "match is not a valid regular expression"
    );
    let pattern = "%C3%A9".repeat(200);
    call("GET", &format!("{prefix}{pattern}"), &empty, 404).await;
    assert_eq!(
        call("GET", &format!("{prefix}{pattern}x"), &empty, 400).await["detail"],
        "match is too long"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn pending_log_fragment_retains_only_its_last_mebibyte() {
    let input = json!({"copies":[{"logs":[{"text":format!("outside{}","x".repeat(1<<20))},{"text":"\ninside"}]}]});
    let result = call(
        "GET",
        "/logs?match=outside%7Cinside&since_hours=1",
        &input,
        200,
    )
    .await;
    assert_eq!(result, json!({"logs":"inside","filtered":true}));
}

#[tokio::test(flavor = "current_thread")]
async fn image_check_skips_pinned_refs_and_mixed_copies_before_pulling() {
    for reference in ["demo@sha256:abc", "sha256:def", ""] {
        let input = json!({"copies":[{"image_ref":reference}],"pull_error":"would fail"});
        assert_eq!(
            call("POST", "/image-check", &input, 200).await,
            json!({"floating":false,"ref":reference})
        );
    }
    let input = json!({"copies":[{"image_ref":"demo:a"},{"instance":2,"image_ref":"demo:b"}],"pull_error":"would fail"});
    assert_eq!(
        call("POST", "/image-check", &input, 200).await,
        json!({"floating":false,"reason":"its copies run different images"})
    );
    let input = json!({"copies":[{"image_ref":"demo","set_aside":true,"status":"exited"}]});
    assert_eq!(
        call("POST", "/image-check", &input, 404).await,
        json!({"detail":"Container for demo not found"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn image_check_matches_repository_digests_and_keeps_running_set_asides() {
    let input = json!({"copies":[
        {"image_ref":"demo:latest","status":"running","container_id":"first","image_id":"old",
         "repo_digests":["another@wrong","index.docker.io/library/demo@sha256:abc"]},
        {"image_ref":"previous","status":"exited","set_aside":true},
        {"instance":2,"image_ref":"demo:latest","status":"running","set_aside":true,"container_id":"second","image_id":"other",
         "repo_digests":["unrelated@wrong"]}
    ],"latest_id":"new","latest_digests":["docker.io/demo@sha256:def"]});
    assert_eq!(
        call("POST", "/image-check", &input, 200).await,
        json!({
            "floating":true,"ref":"demo:latest","latest":{"id":"new","digest":"sha256:def"},
            "containers":[
                {"instance":1,"status":"running","container_id":"first","image_id":"old","digest":"sha256:abc"},
                {"instance":2,"status":"running","container_id":"second","image_id":"other","digest":"","set_aside":true}
            ]
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn pull_errors_are_structured_and_synthetic_url_queries_are_removed_before_clipping() {
    let input = json!({"copies":[{"image_ref":"demo"}],
        "pull_error":format!("failed   at\nhttps://sample@example.invalid/path?part={} end","x".repeat(500))});
    assert_eq!(
        call("POST", "/image-check", &input, 502).await,
        json!({"detail":{
            "error":"image_check_failed","message":"Could not check demo: failed at https://<redacted>@example.invalid/path?<redacted> end"
        }})
    );
    let input =
        json!({"failure":{"kind":"container_runtime","status":504,"message":"é".repeat(405)}});
    let result = call("POST", "/image-check", &input, 504).await;
    assert_eq!(result["detail"]["message"], "é".repeat(400));
    let input = json!({"failure":{"kind":"daemon"}});
    assert_eq!(
        call("POST", "/image-check", &input, 503).await,
        json!({"detail":"The worker's Docker daemon did not answer."})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn line_counts_need_the_whole_pydantic_integer_syntax() {
    let missing = json!({"copies":[]});
    for lines in [
        "99999999999999999999x",
        "-99999999999999999999x",
        "%2B99999999999999999999x",
        "99999999999999999999.5",
        "%2B-5",
        "--5",
        "5x",
        "",
        "0x10",
        "1e3",
        "_1",
        "1__0",
    ] {
        let result = call("GET", &format!("/logs?lines={lines}"), &missing, 422).await;
        assert_eq!(result["detail"][0]["type"], "int_parsing", "{lines}");
    }
    for lines in [
        "99999999999999999999",
        "-99999999999999999999",
        "%2B5",
        "1_0",
        "%205%20",
        "99999999999999999999.0",
        "99999999999999999999_0",
    ] {
        call("GET", &format!("/logs?lines={lines}"), &missing, 404).await;
    }
    let input = json!({"copies":[{"logs":[{"text":"abc\n".repeat(20)}]}]});
    let result = call("GET", "/logs?lines=1_0", &input, 200).await;
    assert_eq!(result["logs"].as_str().unwrap().lines().count(), 10);
}

#[tokio::test(flavor = "current_thread")]
async fn a_mounted_volume_another_client_replaced_is_an_ordinary_mount() {
    let mut input = json!({"restore_unfinished":true,"critical_targets":{},
        "copies":[{"volumes":[{"name":"v","target":"/data"}]}],
        "restore_volumes":[{"name":"v","replaced":true}]});
    let result = call("DELETE", "?delete_volumes=true", &input, 200).await;
    assert_eq!(result["deleted_volumes"], json!(["v"]));
    assert_eq!(result["failed_volumes"], json!([]));
    assert_eq!(result["replaced_volumes"], json!([]));
    input["restore_volumes"][0]["replaced"] = json!(false);
    let result = call("DELETE", "?delete_volumes=true", &input, 409).await;
    assert_eq!(result["detail"]["critical_set"], "v@?");
}

#[tokio::test(flavor = "current_thread")]
async fn a_volume_gone_by_the_final_read_counts_as_deleted() {
    let mut input = critical();
    input["approved"] = json!(true);
    input["copies"][0]["volumes"][1]["final_created"] = json!("");
    input["copies"][0]["volumes"][2]["final_created"] = json!("");
    let path = format!("{OVERRIDE}&critical_set=a%40v2%2Cz%40v1");
    let result = call("DELETE", &path, &input, 200).await;
    assert_eq!(result["deleted_volumes"], json!(["z", "a", "tmp"]));
    assert_eq!(result["failed_volumes"], json!([]));
    assert_eq!(result["replaced_volumes"], json!([]));
}
