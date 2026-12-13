use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_proxy_directory_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Harness {
    router: Router,
    fixture: Value,
    role: Option<&'static str>,
}
impl Harness {
    fn new(fixture: Value) -> Self {
        Self {
            router: routes(),
            fixture,
            role: Some("owner"),
        }
    }
    async fn call(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/proxies{path}"));
        if let Some(role) = self.role {
            req = req.extension(Caller {
                uid: 1,
                role: role.into(),
            });
        }
        let req = req.extension(Fixture(self.fixture.clone()));
        let req = if body.is_null() {
            req.body(Body::empty())
        } else {
            req.header("content-type", "application/json")
                .body(Body::from(body.to_string()))
        }
        .unwrap();
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        assert_eq!(status, expected, "{method} {path}: {bytes:?}");
        serde_json::from_slice(&bytes).unwrap()
    }
    async fn list(&self) -> Value {
        self.call("GET", "", Value::Null, 200).await
    }
}

fn fixture() -> Value {
    json!({
        "today":"2001-02-03",
        "proxies":[{"id":4,"definition":{"name":"Four","kind":"http","label":"label_D"},
            "state":{"last_exit":"label_A"}}],
        "workers":[{"id":7,"name":"Box","supported":true,"eligible":true,"line":"label_A",
              "direct":["demo"],"entries":[{"proxy_id":4,"slug":"demo","exit":"label_A","running":true}]}],
        "services":[{"slug":"demo","needs":["account_risk","net_raw"],"volumes":["catalog"],
              "records":[{"worker_id":7,"volumes":["record"]}],"devices_per_ip":1}],
        "outcomes":[{"proxy_id":4,"worker_id":7,"tested":true,"exit":"label_B","country":"XX","ms":17},
            {"proxy_id":4,"worker_id":7,"slug":"demo","deployed":true,"started":true,"stopped":true,"pending":true,"exit":"label_A"}]
    })
}

#[tokio::test]
async fn every_operation_checks_caller_before_payload() {
    let mut h = Harness::new(json!({}));
    for (method, path) in [
        ("GET", ""),
        ("POST", ""),
        ("POST", "/import"),
        ("PATCH", "/4"),
        ("DELETE", "/4"),
        ("POST", "/4/test"),
        ("GET", "/4/copies/needs"),
        ("POST", "/4/copies"),
        ("POST", "/4/copies/7/demo/start"),
        ("DELETE", "/4/copies/7/demo"),
        ("POST", "/4/reset-usage"),
    ] {
        for (role, status, detail) in [
            (None, 401, "Not authenticated"),
            (Some("reader"), 403, "Read-only token"),
            (Some("fleet"), 403, "The fleet key only enrolls workers"),
            (Some("writer"), 403, "Owner access required"),
            (Some("unknown"), 403, "Owner access required"),
        ] {
            h.role = role;
            assert_eq!(
                h.call(method, path, Value::Null, status).await,
                json!({"detail":detail})
            );
        }
    }
}

#[tokio::test]
async fn public_metadata_lifecycle_and_validation() {
    let h = Harness::new(json!({"today":"2001-02-03"}));
    h.call("POST", "", json!({}), 400).await;
    h.call(
        "POST",
        "",
        json!({"name":"A","kind":"http","extra":true}),
        501,
    )
    .await;
    let row = h
        .call(
            "POST",
            "",
            json!({"name":" A ","kind":"HTTP","reset_day":4}),
            200,
        )
        .await;
    assert_eq!(row["id"], 1);
    assert_eq!(row["cap"]["period_start"], "2001-02-03");
    assert_eq!(row["cap"]["threshold_pct"], 90);
    assert_eq!(row["kind"], "http");
    assert_eq!(row["port"], 0);
    assert!(
        row["secrets"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v == false)
    );
    for patch in [
        json!({"cap_gb":0.0001}),
        json!({"cap_threshold_pct":101}),
        json!({"reset_day":29}),
        json!({"kind":"other"}),
    ] {
        h.call("PATCH", "/1", patch, 400).await;
    }
    let edited = h
        .call(
            "PATCH",
            "/1",
            json!({"cap_gb":"0.001","cap_threshold_pct":10,"rotating":true}),
            200,
        )
        .await;
    assert_eq!(edited["cap"]["cap_bytes"], 1_000_000);
    assert_eq!(edited["name"], "A");
    assert_eq!(h.list().await["proxies"][0]["rotating"], true);
    assert_eq!(
        h.call("DELETE", "/1", Value::Null, 200).await,
        json!({"status":"deleted"})
    );
    h.call("PATCH", "/1", json!({}), 404).await;
    h.call("DELETE", "/bad", Value::Null, 422).await;
    assert_eq!(h.list().await["proxies"], json!([]));
}

#[tokio::test]
async fn import_is_preview_until_explicit_false_and_never_echoes_invalid_lines() {
    let h = Harness::new(fixture());
    let mut request =
        json!({"text":"# batch\nlabel_A\nlabel_a\ninvalid!\nlabel_D","name_prefix":"Batch"});
    let preview = h.call("POST", "/import", request.clone(), 200).await;
    assert_eq!(
        preview["counts"],
        json!({"ok":1,"duplicate":2,"error":1,"added":0})
    );
    assert_eq!(preview["lines"][1]["duplicate_of_line"], 2);
    assert_eq!(preview["lines"][3]["duplicate_of_proxy"], 4);
    assert!(!preview.to_string().contains("invalid!"));
    request["dry_run"] = json!(0);
    assert_eq!(
        h.call("POST", "/import", request.clone(), 200).await["added"],
        json!([])
    );
    request["dry_run"] = json!(false);
    assert_eq!(
        h.call("POST", "/import", request.clone(), 200).await["added"],
        json!([{"line":2,"id":5}])
    );
    assert_eq!(
        h.call("POST", "/import", request, 200).await["counts"]["ok"],
        0
    );
    assert_eq!(h.list().await["proxies"][1]["name"], "Batch 1");
    h.call(
        "POST",
        "/import",
        json!({"text":"label_A\n".repeat(501)}),
        400,
    )
    .await;
    h.call(
        "POST",
        "/import",
        json!({"text":"label_B","reset_day":30,"dry_run":false}),
        400,
    )
    .await;
    assert_eq!(h.list().await["proxies"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn groups_and_needs_use_observed_labels_and_exclude_the_copy_itself() {
    let mut f = fixture();
    f["proxies"].as_array_mut().unwrap().push(json!({"id":1,"definition":{"name":"One","kind":"socks5","rotating":true},"state":{"last_exit":"label_A"}}));
    f["workers"][0]["entries"].as_array_mut().unwrap().extend([
        json!({"proxy_id":1,"slug":"second","exit":"label_A","running":true}),
        json!({"proxy_id":4,"slug":"third","running":true}),
        json!({"proxy_id":4,"slug":"fourth","exit":"label_B","running":false}),
    ]);
    let h = Harness::new(f);
    let list = h.list().await;
    assert_eq!(list["proxies"][0]["id"], 1);
    assert_eq!(list["proxies"][0]["same_as_lines"], json!([]));
    assert_eq!(list["proxies"][1]["same_as_lines"][0]["worker_id"], 7);
    assert_eq!(
        list["exits"][0]["clashes"][0]["sources"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(list["exits"][1]["rotating"], true);
    assert_eq!(list["exits"][2]["known"], false);
    assert_eq!(list["exits"].as_array().unwrap().len(), 3);
    let needs = h
        .call(
            "GET",
            "/4/copies/needs?slug=demo&worker_id=7",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(needs["needs"], json!(["net_raw", "account_risk"]));
    assert_eq!(needs["volumes"], json!(["record-p4"]));
    assert_eq!(
        needs["same_exit"],
        json!([{"worker_id":7,"worker_name":"Box","proxy_id":null}])
    );
    let needs = h
        .call("GET", "/1/copies/needs?slug=demo", Value::Null, 200)
        .await;
    assert_eq!(needs["volumes"], json!(["catalog-p1"]));
    assert_eq!(needs["same_exit"], json!([]));
    h.call("GET", "/4/copies/needs", Value::Null, 422).await;
    h.call("GET", "/4/copies/needs?slug=other", Value::Null, 404)
        .await;
}

#[tokio::test]
async fn only_observed_worker_results_change_copy_status() {
    let mut h = Harness::new(fixture());
    let mut req = json!({"worker_id":7,"slug":"demo"});
    let denied = h.call("POST", "/4/copies", req.clone(), 400).await;
    assert_eq!(
        denied["detail"]["needs"],
        json!(["net_raw", "account_risk"])
    );
    req["acknowledged"] = json!(["net_admin", "account_risk", "net_raw"]);
    h.fixture["services"][0]["step_up_required"] = json!(true);
    assert_eq!(
        h.call("POST", "/4/copies", req.clone(), 403).await["detail"]["error"],
        "step_up_required"
    );
    h.fixture["services"][0]["step_up_required"] = json!(false);
    h.fixture["outcomes"][1]["deployed"] = json!(false);
    h.call("POST", "/4/copies", req.clone(), 501).await;
    assert_eq!(h.list().await["proxies"][0]["copies"], json!([]));
    h.fixture["outcomes"][1]["deployed"] = json!(true);
    let deployed = h.call("POST", "/4/copies", req, 200).await;
    assert_eq!(deployed["status"], "deployed");
    assert!(deployed["warning"].is_string());
    assert_eq!(
        h.list().await["proxies"][0]["copies"][0]["acknowledged"],
        json!(["net_raw", "account_risk"])
    );
    h.call("POST", "/4/copies/7/demo/other", Value::Null, 400)
        .await;
    assert_eq!(
        h.call("POST", "/4/copies/7/demo/stop", Value::Null, 200)
            .await["status"],
        "stopped"
    );
    assert_eq!(
        h.call("POST", "/4/copies/7/demo/start", json!({}), 200)
            .await["status"],
        "started"
    );
    // The same deployed copy that starts with {} refuses an unsupported option.
    h.call("POST", "/4/copies/7/demo/start", json!({"extra":true}), 501)
        .await;
    h.call("DELETE", "/4", Value::Null, 409).await;
    assert_eq!(
        h.call("DELETE", "/4/copies/7/demo", Value::Null, 202).await["status"],
        "removing"
    );
    assert_eq!(h.list().await["proxies"][0]["copies"][0]["removing"], true);
    h.call("DELETE", "/4", Value::Null, 409).await;
    h.fixture["outcomes"][1]["pending"] = json!(false);
    h.fixture["outcomes"][1]["removed"] = json!(true);
    assert_eq!(
        h.call("DELETE", "/4/copies/7/demo", Value::Null, 200).await["status"],
        "removed"
    );
    h.call("DELETE", "/4", Value::Null, 200).await;
}

#[tokio::test]
async fn test_result_requires_an_eligible_worker_and_matching_observation() {
    let mut h = Harness::new(fixture());
    h.fixture["workers"][0]["eligible"] = json!(false);
    h.call("POST", "/4/test", Value::Null, 503).await;
    h.fixture["outcomes"][0]["worker_id"] = json!(8);
    h.call("POST", "/4/test?worker_id=7", Value::Null, 501)
        .await;
    assert_eq!(h.list().await["proxies"][0]["last_test"], Value::Null);
    h.fixture["outcomes"][0]["worker_id"] = json!(7);
    h.fixture["workers"][0]["eligible"] = json!(true);
    assert_eq!(
        h.call("POST", "/4/test", Value::Null, 200).await,
        json!({"exit_ip":"label_B","country":"XX","ms":17,"worker":"Box"})
    );
    assert_eq!(h.list().await["proxies"][0]["last_test"]["ok"], true);
}

#[tokio::test]
async fn refused_missing_and_unsupported_inputs_do_not_create_records() {
    let mut h = Harness::new(fixture());
    h.fixture["services"][0]["prohibited"] = json!(true);
    let needs = h
        .call("GET", "/4/copies/needs?slug=demo", Value::Null, 200)
        .await;
    assert!(needs["refusal"].is_string());
    for key in ["volumes", "same_exit", "needs"] {
        assert_eq!(needs[key], json!([]));
    }
    let body = json!({"worker_id":7,"slug":"demo","acknowledged":["net_raw","account_risk"]});
    h.call("POST", "/4/copies", body.clone(), 400).await;
    h.fixture["services"][0]["prohibited"] = json!(false);
    h.fixture["services"][0]["records"] = json!([]);
    h.call("POST", "/4/copies", body, 409).await;
    assert_eq!(h.list().await["proxies"][0]["copies"], json!([]));
    h.fixture["workers"][0]["line"] = json!("unmarked");
    h.call("GET", "", Value::Null, 422).await;
}

#[tokio::test]
async fn reset_skips_removing_manual_and_unconfirmed_copies() {
    let mut f = fixture();
    f["proxies"][0]["definition"]["cap_gb"] = json!(1);
    f["proxies"][0]["state"] = json!({"capped_at":"2001-02-01","used_bytes":900000000});
    f["proxies"][0]["copies"] = json!([
        {"worker_id":7,"slug":"pending","stopped_by_cap":true,"removing":true},
        {"worker_id":7,"slug":"manual"},{"worker_id":7,"slug":"demo","stopped_by_cap":true},
        {"worker_id":7,"slug":"unknown","stopped_by_cap":true}
    ]);
    for slug in ["pending", "manual"] {
        f["outcomes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"worker_id":7,"proxy_id":4,"slug":slug,"started":true}));
    }
    let h = Harness::new(f.clone());
    h.call("POST", "/4/copies/7/demo/start", Value::Null, 409)
        .await;
    h.call(
        "POST",
        "/4/copies",
        json!({"worker_id":7,"slug":"demo"}),
        409,
    )
    .await;
    assert_eq!(
        h.call("POST", "/4/reset-usage", Value::Null, 200).await,
        json!({"status":"reset","started":["demo on worker 7"]})
    );
    let row = &h.list().await["proxies"][0];
    assert_eq!(row["cap"]["used_bytes"], 0);
    assert_eq!(row["cap"]["period_start"], "2001-02-03");
    assert_eq!(row["copies"][0]["stopped_by_cap"], false);
    assert_eq!(row["copies"][3]["stopped_by_cap"], true);
    let h = Harness::new(f);
    let raised = h.call("PATCH", "/4", json!({"cap_gb":2}), 200).await;
    assert_eq!(raised["cap"]["used_bytes"], 900000000);
    assert_eq!(raised["cap"]["capped_at"], Value::Null);
    assert_eq!(raised["copies"][0]["stopped_by_cap"], false);
}
