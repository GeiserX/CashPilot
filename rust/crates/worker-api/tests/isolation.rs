use axum::{
    Extension,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const RUNTIMES: &str = "/api/runtimes";
const SELFTEST: &str = "/api/secure-vm/selftest";
const CHECK: &str = "/api/isolation-check";
const GVISOR: &str = "/api/layers/gvisor-check";
const ENABLE: &str = "/api/isolation";
const PROXY: &str = "/api/proxy-test";

async fn send(method: &str, path: &str, input: Value, body: &str, expected: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"isolation":input}))))
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(status, expected, "{method} {path} {bytes:?}");
    if method == "HEAD" {
        assert!(bytes.is_empty());
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn methods_are_exclusive() {
    for path in [SELFTEST, CHECK, GVISOR, ENABLE, PROXY] {
        send("GET", path, json!({}), "", 405).await;
    }
    send("POST", RUNTIMES, json!({}), "", 405).await;
    send("HEAD", RUNTIMES, json!({"runtimes":[]}), "", 405).await;
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_outage_is_distinct_from_empty_inventory() {
    for input in [json!({}), json!({"runtimes":null}), json!({"runtimes":[1]})] {
        assert_eq!(
            send("GET", RUNTIMES, input, "", 503).await,
            json!({"detail":"The Docker daemon is not answering."})
        );
    }
    let result = send(
        "GET",
        RUNTIMES,
        json!({"runtimes":[],"default_runtime":""}),
        "",
        200,
    )
    .await;
    assert_eq!(result["available"], json!([]));
    assert_eq!(result["default"], Value::Null);
}

#[tokio::test(flavor = "current_thread")]
async fn runtimes_are_sorted_unique_and_unsupported() {
    let result = send(
        "GET",
        RUNTIMES,
        json!({"runtimes":["runsc","runc","runsc"],"default_runtime":"runsc"}),
        "",
        200,
    )
    .await;
    assert_eq!(result["available"], json!(["runc", "runsc"]));
    assert_eq!(result["default"], "runsc");
    assert_eq!(result["supported"], false);
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .contains("not a hardening recommendation")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn selftest_requires_confirmed_worker_before_vm_status() {
    for vm in [
        json!({}),
        json!({"confirmed_worker":false,"secure_vm":true,"accepted":true}),
    ] {
        let result = send(
            "POST",
            SELFTEST,
            json!({"selftest":vm}),
            r#"{"confirmed_worker":true}"#,
            401,
        )
        .await;
        assert_eq!(
            result["detail"],
            "Only this worker's own key can ask for a self-test"
        );
    }
    let result = send(
        "POST",
        SELFTEST,
        json!({"selftest":{"confirmed_worker":true,"accepted":true}}),
        "",
        404,
    )
    .await;
    assert_eq!(result["detail"], "This worker is not a Secure VM");
}

#[tokio::test(flavor = "current_thread")]
async fn selftest_needs_an_accepted_request() {
    let mut input = json!({"selftest":{"confirmed_worker":true,"secure_vm":true,"strerror":"Read-only file system"}});
    let result = send("POST", SELFTEST, input.clone(), "", 503).await;
    assert_eq!(
        result["detail"],
        "Could not ask the host: Read-only file system"
    );
    input["selftest"]["accepted"] = json!(true);
    assert_eq!(
        send("POST", SELFTEST, input, "", 200).await,
        json!({"status":"asked"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn busy_and_unavailable_checks_use_fixed_structured_errors() {
    for (path, key, prefix) in [(CHECK, "check", "isolation"), (GVISOR, "gvisor", "gvisor")] {
        for (busy, status, suffix) in [(true, 409, "busy"), (false, 503, "unavailable")] {
            let mut input = json!({});
            input[key] = json!({"busy":busy,"error":"hidden-internal-detail"});
            let result = send("POST", path, input, "", status).await;
            assert_eq!(
                result["detail"]["error"],
                format!("{prefix}_check_{suffix}")
            );
            assert!(!result.to_string().contains("hidden-internal-detail"));
            assert!(
                result["detail"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(if busy {
                        "already running"
                    } else {
                        "did not answer"
                    })
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn exposure_outweighs_incomplete_results_and_clean_requires_completion() {
    let mut check = json!({"findings":[],"status":"isolated"});
    for (complete, expected) in [(false, "could_not_test"), (true, "isolated")] {
        check["complete"] = json!(complete);
        let result = send("POST", CHECK, json!({"check":check}), "", 200).await;
        assert_eq!(result["status"], expected);
        assert_eq!(result["reason"] == "", complete);
    }
    check["reason"] = json!("incomplete");
    check["findings"] =
        json!([{"kind":"example","exposure":true,"detail":"Example","docs":"sample","ignored":1}]);
    let result = send("POST", CHECK, json!({"check":check}), "", 200).await;
    assert_eq!(result["status"], "exposed");
    assert_eq!(result["reason"], "incomplete");
    assert!(result["findings"][0].get("ignored").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn gvisor_needs_nonempty_observations_and_every_result_must_pass() {
    let pass = json!({"name":"a","kernel":true,"dns":true,"kernel_why":"yes","dns_why":"yes"});
    for (observations, state) in [
        (json!([]), "not_installed"),
        (json!([pass]), "green"),
        (json!([pass,{"name":"b","kernel":true,"dns":false}]), "red"),
        (json!([{"name":"b","kernel":false,"dns":true}]), "red"),
        (json!([{"name":"b","kernel":true}]), "red"),
        (
            json!([{"name":"b","error":"failed","kernel":true,"dns":true}]),
            "red",
        ),
    ] {
        let result = send(
            "POST",
            GVISOR,
            json!({"gvisor":{"observations":observations,"state":"green"}}),
            "",
            200,
        )
        .await;
        assert_eq!(result["state"], state);
        assert_eq!(result["network"], "bridge");
        assert_eq!(
            result["runtimes"].as_array().unwrap().len(),
            observations.as_array().unwrap().len()
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn isolation_accepts_only_literal_true_before_observations() {
    for body in [
        "",
        "{",
        "{}",
        "null",
        "[]",
        r#"{"enable":1}"#,
        r#"{"enable":"true"}"#,
        r#"{"enable":false}"#,
    ] {
        let result = send(
            "POST",
            ENABLE,
            json!({"enable":{"applied":true,"outside":[]}}),
            body,
            400,
        )
        .await;
        assert!(
            result["detail"]
                .as_str()
                .unwrap()
                .contains("CASHPILOT_ISOLATION=off")
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn isolation_conflicts_precede_success_and_no_observation_is_an_outage() {
    let body = r#"{"enable":true}"#;
    for key in ["conflict", "runtime_error"] {
        let mut input = json!({"enable":{"applied":true,"outside":[]}});
        input["enable"][key] = json!("synthetic failure");
        assert_eq!(
            send("POST", ENABLE, input, body, 409).await,
            json!({"detail":"synthetic failure"})
        );
    }
    send("POST", ENABLE, json!({}), body, 503).await;
}

#[tokio::test(flavor = "current_thread")]
async fn isolation_keeps_stopped_earners_separate() {
    let input = json!({"enable":{"applied":true,"outside":[
        {"name":"z","running":true},{"name":"a","running":true},{"name":"a","running":true},
        {"name":"z","running":false},{"name":"b","running":false},
        {"name":"c","running":false,"status":"restarting"},
        {"name":"d","running":false,"status":"paused"}
    ]}});
    let result = send("POST", ENABLE, input, r#"{"enable":true,"extra":1}"#, 200).await;
    assert_eq!(result["mode"], "on");
    assert_eq!(result["earners_outside"], json!(["a", "z"]));
    assert_eq!(result["earners_outside_restarting"], json!(["c"]));
    assert_eq!(result["earners_outside_stopped"], json!(["b", "d"]));
    assert_eq!(result["fence"]["state"], "applied");
}

#[tokio::test(flavor = "current_thread")]
async fn isolation_status_restarting_wins_over_running_flag() {
    let input = json!({"enable":{"applied":true,"outside":[
        {"name":"r","running":true,"status":"restarting"},
        {"name":"ok","running":true,"status":"running"},
        {"name":"p","running":true,"status":"paused"}
    ]}});
    let result = send("POST", ENABLE, input, r#"{"enable":true}"#, 200).await;
    assert_eq!(result["earners_outside"], json!(["ok"]));
    assert_eq!(result["earners_outside_restarting"], json!(["r"]));
    assert_eq!(result["earners_outside_stopped"], json!(["p"]));
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_validation_omits_rejected_input_and_context() {
    for body in [
        "",
        "{",
        "{}",
        r#"{"proxy":["do-not-echo"]}"#,
        r#"{"proxy":{"extra":"do-not-echo"}}"#,
        r#"{"proxy":{"kind":["do-not-echo"]}}"#,
    ] {
        let result = send(
            "POST",
            PROXY,
            json!({"proxy_test":{"outcome":"distinct_public"}}),
            body,
            422,
        )
        .await;
        let err = &result["detail"][0];
        assert!(err["loc"].is_array());
        assert!(err.get("input").is_none() && err.get("ctx").is_none());
        assert!(!result.to_string().contains("do-not-echo"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_missing_and_mistyped_fields_have_specific_locations() {
    for (body, loc, kind) in [
        ("{", json!(["body", 1]), "json_invalid"),
        ("{}", json!(["body", "proxy"]), "missing"),
        (
            r#"{"proxy":null}"#,
            json!(["body", "proxy"]),
            "model_attributes_type",
        ),
        (
            r#"{"proxy":{}}"#,
            json!(["body", "proxy", "kind"]),
            "missing",
        ),
        (
            r#"{"proxy":{"kind":1}}"#,
            json!(["body", "proxy", "kind"]),
            "string_type",
        ),
    ] {
        let result = send("POST", PROXY, json!({}), body, 422).await;
        assert_eq!(result["detail"][0]["loc"], loc);
        assert_eq!(result["detail"][0]["type"], kind);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_requires_a_distinct_public_verdict() {
    let body = r#"{"proxy":{"kind":"socks5"},"outcome":"distinct_public"}"#;
    for (outcome, code) in [
        ("invalid", 400),
        ("non_public", 409),
        ("failed", 500),
        ("unknown", 503),
    ] {
        let result = send(
            "POST",
            PROXY,
            json!({"proxy_test":{"outcome":outcome}}),
            body,
            code,
        )
        .await;
        assert!(result.get("exit_ip").is_none());
    }
    send("POST", PROXY, json!({}), body, 503).await;
    let input = json!({"proxy_test":{"outcome":"distinct_public","country":"DE","ms":812}});
    assert_eq!(
        send("POST", PROXY, input, body, 200).await,
        json!({"exit_ip":"93.184.215.14","country":"DE","ms":812})
    );
    let result = send(
        "POST",
        PROXY,
        json!({"proxy_test":{"outcome":"distinct_public"}}),
        body,
        200,
    )
    .await;
    assert_eq!(result["country"], "");
    assert_eq!(result["ms"], Value::Null);
}

// Recorded from the pinned worker (Python 3.13, pydantic 2.13.4): each raw
// body with its 422 detail, or null where the worker accepted the request.
// NaN, Infinity and 1e400 are left out: Python reads them, serde_json does not.
#[tokio::test(flavor = "current_thread")]
async fn proxy_bodies_match_the_recorded_python_validation() {
    let cases: Vec<(String, Value)> =
        serde_json::from_str(include_str!("proxy_test_oracle.json")).unwrap();
    assert_eq!(cases.len(), 208);
    let input = json!({"proxy_test":{"outcome":"distinct_public"}});
    for (body, detail) in cases {
        let expected = if detail.is_null() { 200 } else { 422 };
        let result = send("POST", PROXY, input.clone(), &body, expected).await;
        if !detail.is_null() {
            assert_eq!(result, json!({"detail":detail}), "{body}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_json_syntax_precedes_shape_and_counts_characters() {
    for (body, loc) in [
        (r#"{"proxy":null,}"#, json!(["body", 13])),
        ("{\n  \"a\": 1,\n}", json!(["body", 10])),
        (r#"{"é": 1,}"#, json!(["body", 7])),
        ("{\"a\":\"\u{1F600}\" x}", json!(["body", 9])),
        (r#"{"a":"\u12"}"#, json!(["body", 7])),
        (r#"{"a":"\q"}"#, json!(["body", 6])),
        ("  ", json!(["body", 2])),
    ] {
        let result = send("POST", PROXY, json!({}), body, 422).await;
        assert_eq!(result["detail"][0]["loc"], loc, "{body}");
        assert_eq!(result["detail"][0]["type"], "json_invalid");
    }
    let result = send("POST", PROXY, json!({}), r#"{"proxy":null}"#, 422).await;
    assert_eq!(result["detail"][0]["type"], "model_attributes_type");
}
