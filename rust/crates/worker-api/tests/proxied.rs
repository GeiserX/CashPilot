use axum::{Extension, Router, body::Body, http::Request};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn app(fixture: Value) -> Router {
    routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"proxied":fixture}))))
}

fn proxy() -> Value {
    json!({"kind":"http","host":"fixture.invalid","port":8080})
}

fn deploy() -> Value {
    json!({"earner":{"image":"fixture"},"proxy":proxy()})
}

async fn call(router: &Router, method: &str, path: &str, body: Value, status: u16) -> Value {
    let data = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/proxied/{path}"))
        .header("content-type", "application/json")
        .body(data)
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let code = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(code, status, "{method} {path} {bytes:?}");
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn post(router: &Router, path: &str, body: Value, status: u16) -> Value {
    call(router, "POST", path, body, status).await
}

#[tokio::test(flavor = "current_thread")]
async fn methods_and_integer_paths() {
    let a = app(json!({}));
    for path in ["x/3/deploy", "x/3/logs"] {
        call(&a, "HEAD", path, Value::Null, 405).await;
    }
    call(&a, "GET", "x/3/start", Value::Null, 405).await;
    post(&a, "x/3/logs", Value::Null, 405).await;
    let invalid = post(&a, "x/bad/start", Value::Null, 422).await;
    assert_eq!(invalid["detail"][0]["loc"], json!(["path", "proxy_id"]));
    assert_eq!(
        call(&a, "GET", "x/-1/deploy", Value::Null, 200).await,
        json!({"expected_container":"none"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn missing_copies_and_idempotent_removal() {
    let a = app(json!({}));
    let missing = json!({"detail":"No proxied copy of x through proxy 3 on this worker"});
    for action in ["stop", "start", "start-checked", "restart"] {
        assert_eq!(
            post(&a, &format!("x/3/{action}"), Value::Null, 404).await,
            missing
        );
    }
    assert_eq!(call(&a, "GET", "x/3/logs", Value::Null, 404).await, missing);
    assert_eq!(
        call(&a, "DELETE", "x/3", Value::Null, 200).await,
        json!({"status":"removed","containers":[]})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn lifecycle_and_checked_replacement_are_scoped_to_one_copy() {
    let a =
        app(json!({"persist":true,"observations":{"x/3":{"exit_ip":"192.0.2.4","country":"FI"}}}));
    let created = post(&a, "x/3/deploy", deploy(), 200).await;
    assert_eq!(created["status"], "deployed");
    assert_eq!(created["container_id"].as_str().unwrap().len(), 64);
    assert_eq!(created["tunnel_id"].as_str().unwrap().len(), 64);
    assert_eq!(created["exit"], json!({"ip":"192.0.2.4","country":"FI"}));
    let id = &created["container_id"];
    assert_eq!(
        call(&a, "GET", "x/03/deploy", Value::Null, 200).await,
        json!({"expected_container":id})
    );
    assert_eq!(
        call(&a, "GET", "x/4/deploy", Value::Null, 200).await,
        json!({"expected_container":"none"})
    );
    assert_eq!(
        post(&a, "x/3/stop", Value::Null, 200).await,
        json!({"status":"stopped","was_running":true})
    );
    assert_eq!(
        post(&a, "x/3/stop", Value::Null, 200).await["was_running"],
        false
    );
    let mut replace = deploy();
    replace["only_if_running"] = json!(true);
    replace["expected_container"] = id.clone();
    post(&a, "x/3/deploy", replace.clone(), 409).await;
    assert!(post(&a, "x/3/restart", Value::Null, 409).await["detail"].is_string());
    let stopped = post(&a, "x/3/restart", json!({"report_stopped":true}), 409).await;
    assert_eq!(stopped["detail"]["error"], "proxied_copy_stopped");
    assert_eq!(
        post(&a, "x/3/start", Value::Null, 200).await,
        json!({"status":"started","exit":created["exit"]})
    );
    assert_eq!(
        post(&a, "x/3/restart", Value::Null, 200).await,
        json!({"status":"restarted","restarted":"cashpilot-x-p3"})
    );
    let replaced = post(&a, "x/3/deploy", replace, 200).await;
    assert_ne!(replaced["container_id"], created["container_id"]);
    call(&a, "DELETE", "x/3", Value::Null, 200).await;
    assert_eq!(
        call(&a, "GET", "x/3/deploy", Value::Null, 200).await["expected_container"],
        "none"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn shared_tunnel_deploy_keeps_peer_and_replaces_only_the_checked_copy() {
    let a = app(json!({
        "persist": true,
        "copies": [{"slug":"peer","proxy_id":7,"container_id":"copy-b"}],
        "observations": {
            "demo/7": {"exit_ip":"192.0.2.8","country":"ES"},
            "demo/8": {"exit_ip":"192.0.2.7","country":"FI"}
        }
    }));
    let first = post(&a, "demo/7/deploy", deploy(), 200).await;
    let mut replacement = deploy();
    replacement["only_if_running"] = json!(true);
    replacement["expected_container"] = first["container_id"].clone();
    let second = post(&a, "demo/7/deploy", replacement.clone(), 200).await;
    assert_ne!(first["container_id"], second["container_id"]);
    assert_eq!(second["tunnel_id"], first["tunnel_id"]);
    assert_eq!(second["exit"], json!({"ip":"192.0.2.8","country":"ES"}));
    let stale = post(&a, "demo/7/deploy", replacement, 409).await;
    assert_eq!(stale["detail"]["current_container"], second["container_id"]);
    assert_eq!(
        call(&a, "GET", "peer/7/deploy", Value::Null, 200).await,
        json!({"expected_container":"copy-b"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_and_checked_target_errors() {
    let a = app(
        json!({"version":"v3.0.0","copies":[{"slug":"x","proxy_id":3,"container_id":"old","replace_on_start":true}]}),
    );
    let legacy = post(&a, "x/3/deploy", deploy(), 409).await;
    assert!(
        legacy["detail"]
            .as_str()
            .unwrap()
            .contains("CashPilotClub v3.0.0")
    );
    let mut body = deploy();
    body["expected_container"] = json!("none");
    let changed = post(&a, "x/3/deploy", body, 409).await;
    assert_eq!(changed["detail"]["error"], "deploy_target_changed");
    assert_eq!(changed["detail"]["current_container"], "old");
    let legacy = post(&a, "x/3/start", Value::Null, 409).await;
    assert!(
        legacy["detail"]
            .as_str()
            .unwrap()
            .contains("Start the copy again")
    );
    for body in [
        Value::Null,
        json!({"proxy":proxy(),"expected_container":"none"}),
        json!({"proxy":proxy(),"expected_container":"wrong"}),
    ] {
        assert_eq!(post(&a, "x/3/start-checked", body, 409).await, changed);
    }
    assert_eq!(
        post(
            &a,
            "x/3/start",
            json!({"proxy":proxy(),"expected_container":null}),
            409
        )
        .await,
        changed
    );
    post(
        &a,
        "x/3/start-checked",
        json!({"proxy":proxy(),"expected_container":"old"}),
        200,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn shared_start_offer_binds_selection_and_all_observed_ids() {
    let x = "a".repeat(64);
    let y = "b".repeat(64);
    let a = app(json!({"persist":true,"copies":[
        {"slug":"x","proxy_id":3,"container_id":x,"replace_on_start":true},
        {"slug":"y","proxy_id":3,"container_id":y},
        {"slug":"w","proxy_id":3,"container_id":"c".repeat(64),"held":true},
        {"slug":"z","proxy_id":3,"container_id":"separate","isolated":true}
    ]}));
    let ids = || async {
        let mut ids = Vec::new();
        for slug in ["x", "y", "w", "z"] {
            let path = format!("{slug}/3/deploy");
            ids.push(call(&a, "GET", &path, Value::Null, 200).await["expected_container"].clone());
        }
        ids
    };
    let before = ids().await;
    let offer = post(&a, "x/3/start-checked", json!({"proxy":proxy()}), 409).await;
    let detail = &offer["detail"];
    assert_eq!(detail["error"], "confirm_proxy_start_targets");
    assert_eq!(detail["expected_containers"], json!({"x":x,"y":y}));
    assert_eq!(detail["group_approval"].as_str().unwrap().len(), 64);
    let body = json!({"proxy":proxy(),"expected_containers":detail["expected_containers"],"group_approval":detail["group_approval"]});
    let mut swapped = body.clone();
    swapped["expected_containers"] = json!({"x":y,"y":x});
    for (path, invalid) in [
        ("y/3/start-checked", body.clone()),
        ("x/3/start-checked", swapped),
    ] {
        assert_eq!(
            post(&a, path, invalid, 409).await["detail"]["error"],
            "invalid_proxy_start_approval"
        );
    }
    assert_eq!(ids().await, before);
    assert_eq!(
        post(&a, "x/3/start-checked", body, 200).await["status"],
        "started"
    );
    // The moved members get new containers; the held peer and the isolated copy keep theirs.
    let after = ids().await;
    for i in 0..2 {
        assert_eq!(after[i].as_str().unwrap().len(), 64);
        assert_ne!(after[i], before[i]);
    }
    assert_ne!(after[0], after[1]);
    assert_eq!(after[2..], before[2..]);
    // The next Start is in place and keeps every ID.
    post(&a, "x/3/start-checked", json!({"proxy":proxy()}), 200).await;
    post(&a, "y/3/start-checked", json!({"proxy":proxy()}), 200).await;
    assert_eq!(ids().await, after);
}

#[tokio::test(flavor = "current_thread")]
async fn start_replacement_skips_held_peers() {
    let x = "a".repeat(64);
    let a = app(json!({"copies":[
        {"slug":"x","proxy_id":3,"container_id":x,"replace_on_start":true,"recorded_id":x},
        {"slug":"y","proxy_id":3,"container_id":"b".repeat(64),"held":true}
    ]}));
    post(&a, "x/3/start-checked", json!({"proxy":proxy()}), 200).await;
    let a = app(json!({"copies":[
        {"slug":"x","proxy_id":3,"container_id":x,"replace_on_start":true,"held":true},
        {"slug":"y","proxy_id":3,"container_id":"b".repeat(64),"held":true}
    ]}));
    let changed = post(&a, "x/3/start-checked", json!({"proxy":proxy()}), 409).await;
    assert_eq!(changed["detail"]["error"], "deploy_target_changed");
    assert_eq!(changed["detail"]["current_container"], x);
}

#[tokio::test(flavor = "current_thread")]
async fn held_and_tripped_copies_require_owner_start() {
    let a = app(
        json!({"persist":true,"copies":[{"slug":"x","proxy_id":3,"container_id":"c","tripped":true,"held":true,"status":"exited"}]}),
    );
    let cap = json!({"proxy":proxy(),"unless_tripped":true});
    assert_eq!(
        post(&a, "x/3/start-checked", cap.clone(), 409).await["detail"]["error"],
        "tunnel_tripped"
    );
    post(&a, "x/3/restart", Value::Null, 409).await;
    post(&a, "x/3/start", Value::Null, 200).await;
    post(&a, "x/3/start-checked", cap, 200).await;
}

#[tokio::test(flavor = "current_thread")]
async fn restart_distinguishes_stopped_from_transient_or_unfinished() {
    for (state, status, structured) in [
        (json!({"status":"created"}), 409, true),
        (json!({"status":"exited"}), 409, true),
        (json!({"status":"restarting"}), 409, false),
        (json!({"held":true,"unfinished":true}), 409, false),
        (json!({"not_ready":true}), 503, false),
        (json!({"tunnel_missing":true}), 503, false),
    ] {
        let mut copy = state;
        copy["slug"] = json!("x");
        copy["proxy_id"] = json!(3);
        copy["container_id"] = json!("c");
        let a = app(json!({"copies":[copy]}));
        let r = post(&a, "x/3/restart", json!({"report_stopped":true}), status).await;
        assert_eq!(r["detail"].is_object(), structured);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn stop_wanted_state_and_durability_warning() {
    let a = app(json!({"copies":[
        {"slug":"x","proxy_id":3,"container_id":"c","status":"exited"},
        {"slug":"x","proxy_id":4,"container_id":"d","status":"exited","legacy":true}
    ],"observations":{"x/3":{"flush_error":"synthetic failure"}}}));
    let r = post(&a, "x/3/stop", Value::Null, 200).await;
    assert_eq!(r["was_running"], true);
    assert_eq!(r["durable"], false);
    assert_eq!(r["warning_wire"]["code"], "reason.tunnel.stop_not_durable");
    assert_eq!(
        post(&a, "x/4/stop", Value::Null, 200).await["was_running"],
        false
    );
}

#[tokio::test(flavor = "current_thread")]
async fn deletion_keeps_shared_inventory_until_last_member() {
    let a = app(json!({"persist":true,"copies":[
        {"slug":"x","proxy_id":3,"container_id":"c"},
        {"slug":"y","proxy_id":3,"container_id":"d"},
        {"slug":"z","proxy_id":3,"container_id":"e","legacy":true}
    ]}));
    for (path, names) in [
        ("x/3", json!(["cashpilot-x-p3"])),
        ("y/3", json!(["cashpilot-y-p3", "cashpilot-tunnel-p3"])),
        ("z/3", json!(["cashpilot-z-p3", "cashpilot-tunnel-z-p3"])),
        ("x/3", json!([])),
    ] {
        assert_eq!(
            call(&a, "DELETE", path, Value::Null, 200).await,
            json!({"status":"removed","containers":names})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn deploy_delete_and_lookup_observations_are_keyed() {
    let a = app(
        json!({"observations":{"x/3":{"deploying":true},"x/4":{"removing":true},"x/5":{"lookup_failed":true},"x/6":{"deadline_elapsed":true}}}),
    );
    call(&a, "DELETE", "x/3", Value::Null, 503).await;
    call(&a, "DELETE", "y/3", Value::Null, 200).await;
    post(&a, "x/4/deploy", deploy(), 409).await;
    post(&a, "x/3/deploy", deploy(), 200).await;
    call(&a, "GET", "x/5/deploy", Value::Null, 503).await;
    post(&a, "x/6/deploy", deploy(), 409).await;
}

#[tokio::test(flavor = "current_thread")]
async fn routed_deploy_refuses_existing_routes_or_direct_instances() {
    let a = app(
        json!({"copies":[{"slug":"x","proxy_id":4,"container_id":"c","routed":true}],"catalog":{"y":{"direct":["cashpilot-y"]}}}),
    );
    let mut body = deploy();
    body["routed"] = json!(true);
    body["earner"]["volumes"] = json!({"service-data":{}});
    for (path, expected) in [
        ("x/3/deploy", "cashpilot-x-p4"),
        ("y/3/deploy", "cashpilot-y"),
    ] {
        let r = post(&a, path, body.clone(), 409).await;
        assert!(r["detail"].as_str().unwrap().contains(expected));
    }
    post(&a, "z/3/deploy", body, 200).await;
    post(&a, "y/3/deploy", deploy(), 200).await;
}

#[tokio::test(flavor = "current_thread")]
async fn lost_reply_retains_the_routed_copy() {
    let a = app(json!({"persist":true,"observations":{"x/3":{"lost_deploy_reply":true}}}));
    let mut body = deploy();
    body["routed"] = json!(true);
    let lost = post(&a, "x/3/deploy", body.clone(), 503).await;
    assert_eq!(lost["detail"]["error"], "routed_copy_may_exist");
    post(&a, "x/4/deploy", body, 409).await;
    post(&a, "x/3/start", Value::Null, 409).await;
}

#[tokio::test(flavor = "current_thread")]
async fn lost_first_start_reply_leaves_a_copy_only_if_running_refuses() {
    for (status, code) in [(None, 409), (Some("running"), 503)] {
        let mut facts = json!({"lost_deploy_reply":true});
        if let Some(status) = status {
            facts["lost_deploy_status"] = json!(status);
        }
        let a = app(json!({"persist":true,"observations":{"x/3":facts}}));
        post(&a, "x/3/deploy", deploy(), 503).await;
        let mut body = deploy();
        body["only_if_running"] = json!(true);
        body["expected_container"] =
            call(&a, "GET", "x/3/deploy", Value::Null, 200).await["expected_container"].clone();
        let r = post(&a, "x/3/deploy", body, code).await;
        if code == 409 {
            assert_eq!(
                r["detail"],
                "cashpilot-x-p3 is not running, so it was left as it was"
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reserved_absent_id_is_not_a_synthetic_copy() {
    let a = app(json!({"copies":[{"slug":"x","proxy_id":3,"container_id":"none"}]}));
    let r = call(&a, "GET", "x/3/deploy", Value::Null, 503).await;
    assert_eq!(r["detail"], "Invalid synthetic copy");
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_body_does_not_echo_rejected_input() {
    let a = app(json!({}));
    let r = post(
        &a,
        "x/3/deploy",
        json!({"earner":{"image":"fixture"},"proxy":{"ignored":"never-repeat-this"}}),
        422,
    )
    .await;
    assert_eq!(
        r,
        json!({"detail":[{"loc":["body","proxy","kind"],"type":"missing","msg":"Field required"}]})
    );
    post(&a, "x/3/deploy", Value::Null, 422).await;
    post(&a, "x/3/start", json!({}), 422).await;
    post(&a, "x/3/restart", json!({"report_stopped":[]}), 422).await;
    post(
        &a,
        "x/3/start",
        json!({"proxy":{"kind":"unknown"},"expected_containers":{}}),
        409,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn copy_constraints_and_resource_bounds() {
    let a = app(json!({}));
    for (field, value, status) in [
        ("ports", json!({"80/tcp":8080}), 400),
        ("network_mode", json!("bridge"), 400),
        ("instance", json!(2), 400),
        ("volumes", json!({"/x-p3":{}}), 400),
        ("volumes", json!({"data-p4":{}}), 400),
        ("cap_add", json!(["CAP_SYS_ADMIN", "all"]), 400),
        ("devices", json!(["/fixture"]), 400),
        ("privileged", json!(true), 403),
        ("runtime_choice", json!("runc"), 400),
        ("resources", json!({"cpu_shares":1}), 400),
        ("resources", json!({"cpu_shares":262145}), 400),
        ("resources", json!({"oom_score_adj":1001}), 400),
        ("resources", json!({"mem_limit":"1tb"}), 400),
        (
            "resources",
            json!({"cpu_shares":262144,"oom_score_adj":-1000,"mem_limit":"768m"}),
            200,
        ),
        ("settle_seconds", json!(601), 422),
        ("settle_seconds", json!(600), 200),
        ("expect_image", json!("short"), 422),
    ] {
        let mut body = deploy();
        body["earner"][field] = value;
        post(&a, "x/3/deploy", body, status).await;
    }
    for (length, status) in [(255, 200), (256, 400)] {
        let mut body = deploy();
        let volume = format!("{}-p3", "a".repeat(length - 3));
        body["earner"]["volumes"] = json!({(volume):{}});
        post(&a, "x/3/deploy", body, status).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn acknowledgement_order_and_catalog_limits() {
    let a = app(
        json!({"catalog":{"x":{"cap_add":["NET_RAW","NET_ADMIN"],"tun_device":true,"proxy_risk":true,"udp":true}},"observations":{"x/3":{"wireguard_valid":true}}}),
    );
    let mut body = deploy();
    body["earner"]["cap_add"] = json!(["net_raw", "NET_ADMIN"]);
    body["earner"]["devices"] = json!(["/dev/net/tun"]);
    body["proxy"] = json!({"kind":"wireguard"});
    body["acknowledged"] = json!([]);
    for needs in [
        json!(["net_admin", "net_raw"]),
        json!(["tun_device"]),
        json!(["no_inbound"]),
        json!(["account_risk"]),
    ] {
        let r = post(&a, "x/3/deploy", body.clone(), 400).await;
        assert_eq!(r["detail"]["error"], "acknowledge_reduced_isolation");
        assert_eq!(r["detail"]["needs"], needs);
        body["acknowledged"]
            .as_array_mut()
            .unwrap()
            .extend(needs.as_array().unwrap().iter().cloned());
    }
    post(&a, "x/3/deploy", body.clone(), 200).await;
    body["proxy"] = proxy();
    post(&a, "x/3/deploy", body.clone(), 400).await;
    post(&a, "y/3/deploy", body, 403).await;
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_kind_host_and_port_validation() {
    let a = app(json!({}));
    for (host, port, status) in [
        ("a".repeat(253), 1, 200),
        ("a".repeat(254), 1, 400),
        ("x".into(), 65535, 200),
        ("x".into(), 65536, 400),
        ("x".into(), 0, 400),
        ("bad host".into(), 80, 400),
    ] {
        let mut body = deploy();
        body["proxy"] = json!({"kind":"socks5","host":host,"port":port});
        post(&a, "x/3/deploy", body, status).await;
    }
    for kind in ["other", "tailscale", "wireguard"] {
        post(&a, "x/3/start", json!({"proxy":{"kind":kind}}), 400).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn logs_filter_then_tail_and_cap_the_window() {
    let a = app(
        json!({"copies":[{"slug":"x","proxy_id":3,"container_id":"c","logs":[
            {"age_hours":24.1,"text":"Error 0\n"},{"age_hours":24,"text":"Error 1\n"},
            {"age_hours":1.5,"text":"Error 2\n"},{"text":"ok\n"}
        ]}]}),
    );
    for (query, expected) in [
        ("?lines=0&match=%28", json!({"logs":"ok\n"})),
        ("?lines=2&since_hours=1", json!({"logs":"Error 2\nok\n"})),
        (
            "?since_hours=48&match=%5EError",
            json!({"logs":"Error 1\nError 2","filtered":true}),
        ),
        (
            "?since_hours=48&match=Error&lines=-2",
            json!({"logs":"Error 2","filtered":true}),
        ),
        (
            "?since_hours=1.49&match=Error",
            json!({"logs":"","filtered":true}),
        ),
    ] {
        assert_eq!(
            call(&a, "GET", &format!("x/3/logs{query}"), Value::Null, 200).await,
            expected
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn logs_limits_and_bad_filters_are_checked_before_lookup() {
    let logs = vec![json!({"text":"x\n"}); 1001];
    let a = app(json!({"copies":[{"slug":"x","proxy_id":3,"container_id":"c","logs":logs}]}));
    for (query, n) in [("", 50), ("?lines=5000", 1000), ("?lines=1", 1)] {
        let r = call(&a, "GET", &format!("x/3/logs{query}"), Value::Null, 200).await;
        assert_eq!(r["logs"].as_str().unwrap().lines().count(), n);
    }
    for (pattern, status) in [
        ("%28".to_string(), 400),
        ("x".repeat(200), 404),
        ("x".repeat(201), 400),
    ] {
        call(
            &a,
            "GET",
            &format!("missing/3/logs?match={pattern}&since_hours=1"),
            Value::Null,
            status,
        )
        .await;
    }
    for query in ["lines=x", "since_hours=x"] {
        call(&a, "GET", &format!("x/3/logs?{query}"), Value::Null, 422).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn operation_errors_follow_validation_and_never_forward_unknown_diagnostics() {
    for (kind, code) in [
        ("tunnel", 502),
        ("refusal", 403),
        ("network", 409),
        ("missing", 404),
        ("unavailable", 503),
        ("unexpected", 500),
        ("api_error", 409),
    ] {
        let a = app(
            json!({"observations":{"x/3":{"failure":{"kind":kind,"message":"  synthetic   diagnostic  ","status_code":502}}}}),
        );
        let r = post(&a, "x/3/stop", Value::Null, code).await;
        assert_eq!(call(&a, "DELETE", "x/3", Value::Null, code).await, r);
        assert_eq!(post(&a, "x/3/start", Value::Null, code).await, r);
        assert_eq!(post(&a, "x/3/restart", Value::Null, code).await, r);
        assert_eq!(post(&a, "x/3/deploy", deploy(), code).await, r);
        assert_eq!(call(&a, "GET", "x/3/logs", Value::Null, code).await, r);
        post(&a, "x/3/start", json!({}), 422).await;
        if kind == "unexpected" {
            assert_eq!(r["detail"], "The proxied copy operation failed");
        }
        if kind == "api_error" {
            assert_eq!(
                r["detail"],
                "Docker refused the container: synthetic diagnostic"
            );
        }
    }
}
