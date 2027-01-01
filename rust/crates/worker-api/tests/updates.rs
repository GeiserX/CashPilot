use axum::{Extension, body::Body, http::Request};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const INFO: &str = "/api/update/info";
const UPDATE: &str = "/api/update/self";

async fn call(method: &str, path: &str, f: Value, body: &str) -> (u16, Value) {
    let app = routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"updates":f}))));
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn project() -> Value {
    json!({
        "worker":{"working_dir":"/sample","project":"demo","service":"w","image":"worker:3.5"},
        "ui":{"project":"demo","service":"ui","image":"dashboard:3.5"},
        "resolved":{"w":{"image":"worker:3.5.1"},"ui":{}},
        "helper":{"id":"1234567890abcdef"}
    })
}

async fn refused(f: Value, text: &str) {
    let (code, body) = call("POST", UPDATE, f, "").await;
    assert_eq!(code, 409, "{body}");
    assert_eq!(body["detail"]["error"], "self_update_unavailable");
    assert!(
        body["detail"]["message"].as_str().unwrap().contains(text),
        "{body}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn missing_worker_has_empty_facts_and_manual_refusal() {
    assert_eq!(
        call("GET", INFO, json!({}), "").await,
        (
            200,
            json!({
                "compose_managed":false, "working_dir":"", "project":"", "worker_image":"",
                "ui_image":"", "updater_running":false, "docker_access":"socket",
                "proxy_policy_current":null, "proxy_policy_fix":null, "upgrade_lock":false
            })
        )
    );
    refused(json!({}), "cannot identify its own container").await;
}

#[tokio::test(flavor = "current_thread")]
async fn facts_describe_the_running_install_and_ui_visibility() {
    let expected = cashpilot_socket_policy::digest().unwrap();
    let base_dir = std::env::temp_dir().join(format!(
        "cp-worker-api-facts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base_dir).unwrap();
    let digest_path = base_dir.join("policy.digest");
    std::fs::write(&digest_path, format!(" {expected} \n")).unwrap();

    let mut f = project();
    f["upgrade_mode"] = json!("announce");
    f["updater_status"] = json!("running");
    f["proxy"] = json!({"digest_path": digest_path.to_str().unwrap(), "raw_socket_usable": true});
    assert_eq!(
        call("GET", INFO, f.clone(), "").await,
        (
            200,
            json!({
                "compose_managed":true, "working_dir":"/sample", "project":"demo",
                "worker_image":"worker:3.5", "ui_image":"dashboard:3.5", "updater_running":true,
                "docker_access":"proxy_and_socket", "proxy_policy_current":true,
                "proxy_policy_fix":null, "upgrade_lock":true
            })
        )
    );
    for (error, flag) in [
        ("proxy", Some(true)),
        ("other", Some(false)),
        ("missing", None),
    ] {
        f["ui_error"] = json!(error);
        let (_, facts) = call("GET", INFO, f.clone(), "").await;
        assert_eq!(facts["ui_image"], "");
        assert_eq!(facts.get("ui_by_hand").map(|v| v.as_bool().unwrap()), flag);
    }
    let _ = std::fs::remove_dir_all(&base_dir);
}

#[tokio::test(flavor = "current_thread")]
async fn outdated_policy_uses_install_type_and_release_for_guidance() {
    let mut f = project();
    f["proxy"] = json!({"digest_path": "/nonexistent/cashpilot/policy.digest"});
    f["version"] = json!("3.5.1");
    let (_, facts) = call("GET", INFO, f.clone(), "").await;
    assert_eq!(facts["docker_access"], "proxy");
    assert_eq!(facts["proxy_policy_current"], false);
    let guidance = &facts["proxy_policy_fix"];
    assert_eq!(guidance["kind"], "compose");
    assert_eq!(guidance["release"], "v3.5.1");
    assert_eq!(
        guidance["command"],
        "docker compose pull cashpilot-socket-proxy cashpilot-worker"
    );
    assert_eq!(
        guidance["recreate"],
        "docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker"
    );
    assert!(
        guidance["url"]
            .as_str()
            .unwrap()
            .ends_with("/v3.5.1/docker-compose.yml")
    );
    f["worker"] = json!({});
    f["version"] = json!("4.0.0");
    let (_, facts) = call("GET", INFO, f.clone(), "").await;
    let unraid = &facts["proxy_policy_fix"];
    assert_eq!(unraid["kind"], "unraid");
    assert_eq!(unraid["release"], "v4.0.0");
    assert_eq!(unraid["command"], "drumsergio/cashpilot-socket-proxy:4.0.0");
    assert!(unraid.get("recreate").is_none());
    assert!(unraid.get("promote").is_none());
    f["version"] = json!("dev");
    let (_, facts) = call("GET", INFO, f, "").await;
    assert_eq!(facts["proxy_policy_fix"]["kind"], "unraid");
    assert_eq!(
        facts["proxy_policy_fix"]["command"],
        "drumsergio/cashpilot-socket-proxy:latest"
    );
    assert!(facts["proxy_policy_fix"].get("recreate").is_none());
    assert!(
        facts["proxy_policy_fix"]["url"]
            .as_str()
            .unwrap()
            .contains("/main/")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn p1_4_update_info_reads_proxy_digest_file_current_mismatched_missing_and_custom() {
    let expected = cashpilot_socket_policy::digest().unwrap();
    let base_dir = std::env::temp_dir().join(format!(
        "cp-worker-api-p1-4-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base_dir).unwrap();
    let digest_path = base_dir.join("policy.digest");

    let mut f = project();
    f["version"] = json!("4.0.0");
    // Deliberately include stale fixture fields to prove they are ignored in favor of
    // cashpilot_socket_policy::digest() and the live digest_path file (M4).
    f["proxy"] = json!({
        "digest_path": digest_path.to_str().unwrap(),
        "policy": "bogus-fixture-policy",
        "expected_policy": "bogus-fixture-expected",
    });

    // 1. Missing digest file -> not current, fix guidance present.
    let (status, facts) = call("GET", INFO, f.clone(), "").await;
    assert_eq!(status, 200);
    assert_eq!(facts["proxy_policy_current"], false);
    assert!(facts["proxy_policy_fix"].is_object());

    // 2. Current digest -> current, no fix guidance.
    std::fs::write(&digest_path, format!("{expected}\n")).unwrap();
    let (status, facts) = call("GET", INFO, f.clone(), "").await;
    assert_eq!(status, 200);
    assert_eq!(facts["proxy_policy_current"], true);
    assert!(facts["proxy_policy_fix"].is_null());

    // 3. Mismatched digest -> not current, fix guidance present.
    std::fs::write(&digest_path, "0000000000000000\n").unwrap();
    let (status, facts) = call("GET", INFO, f.clone(), "").await;
    assert_eq!(status, 200);
    assert_eq!(facts["proxy_policy_current"], false);
    assert!(facts["proxy_policy_fix"].is_object());

    // 4. Custom policy marker -> not current, fix guidance present.
    std::fs::write(&digest_path, "custom policy\n").unwrap();
    let (status, facts) = call("GET", INFO, f, "").await;
    assert_eq!(status, 200);
    assert_eq!(facts["proxy_policy_current"], false);
    assert!(facts["proxy_policy_fix"].is_object());

    let _ = std::fs::remove_dir_all(&base_dir);
}

#[tokio::test(flavor = "current_thread")]
async fn worker_lock_precedes_busy_and_outage_but_info_reports_outage() {
    let mut f = json!({"runtime_error":"unavailable","busy":true});
    for mode in [
        "announce",
        " Announce ",
        "anounce",
        "off",
        " ",
        "\u{a0}",
        "managed!",
    ] {
        f["upgrade_mode"] = json!(mode);
        refused(f.clone(), "CASHPILOT_UPGRADE_MODE").await;
    }
    assert_eq!(
        call("GET", INFO, f.clone(), "").await,
        (503, json!({"detail":"unavailable"}))
    );
    f["upgrade_mode"] = Value::Null;
    refused(f.clone(), "An update is already running.").await;
    f["busy"] = json!(false);
    for mode in [None, Some(""), Some("managed"), Some(" Managed ")] {
        f["upgrade_mode"] = json!(mode);
        assert_eq!(
            call("POST", UPDATE, f.clone(), "").await,
            (503, json!({"detail":"unavailable"}))
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn update_ignores_request_fields_and_truncates_the_observed_id() {
    for body in [
        r#"{"working_dir":"/ignored","services":["ignored"],"helper":{"id":"ignored"}}"#,
        "invalid",
    ] {
        assert_eq!(
            call(
                "POST",
                "/api/update/self?service=ignored&upgrade_mode=announce",
                project(),
                body
            )
            .await,
            (
                200,
                json!({"status":"updating","working_dir":"/sample","services":["w","ui"],"updater_id":"1234567890ab"})
            )
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn scope_uses_unique_visible_services_in_the_same_project() {
    for ui in [
        json!({"service":"ui","project":"foreign"}),
        json!({"service":"w","project":"demo"}),
        json!(null),
    ] {
        let mut f = project();
        f["ui"] = ui;
        f["updater_status"] = json!("exited");
        assert_eq!(
            call("POST", UPDATE, f, "").await.1["services"],
            json!(["w"])
        );
    }
    let mut f = project();
    f["ui_error"] = json!("proxy");
    assert_eq!(
        call("POST", UPDATE, f, "").await.1["services"],
        json!(["w"])
    );
    let mut f = project();
    f["worker"]["service"] = Value::Null;
    assert_eq!(
        call("POST", UPDATE, f, "").await.1["services"],
        json!(["ui"])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn project_refusals_precede_preflight() {
    for (worker, needle) in [
        (json!({}), "not managed by Docker Compose"),
        (json!({"working_dir":"C:/sample"}), "Windows path"),
        (json!({"working_dir":"/sample"}), "no service name label"),
        (
            json!({"working_dir":"/sample","service":"w","env_files":"/one,relative"}),
            "/one, relative",
        ),
    ] {
        refused(
            json!({"worker":worker,"preflight":{"error":"timeout"}}),
            needle,
        )
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn update_contention_and_simulated_helper_failures_are_distinct() {
    let mut f = project();
    f["updater_status"] = json!("running");
    f["preflight"] = json!({"error":"timeout"});
    refused(f, "An update is already running.").await;
    let mut f = project();
    f["helper"] = json!({"status_code":409,"proxy_refusal":"denied"});
    refused(f.clone(), "the helper name is in use").await;
    f["helper"]["status_code"] = json!(403);
    refused(f.clone(), "Not updating. denied").await;
    f["helper"] = json!({"status_code":500});
    assert_eq!(
        call("POST", UPDATE, f, "").await,
        (
            503,
            json!({"detail":"Docker refused to start the update helper."})
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_config_keeps_the_last_six_hundred_characters() {
    let mut f = project();
    let tail = "ñ".repeat(600);
    f["preflight"] = json!({"exit_code":3,"stderr":format!("discard{tail}  ")});
    let (status, body) = call("POST", UPDATE, f.clone(), "").await;
    assert_eq!(status, 409);
    assert_eq!(
        body["detail"]["message"],
        format!("Not updating: docker compose rejected the configuration: {tail}")
    );
    f["preflight"]["stderr"] = json!(" ");
    refused(f, "exit 3").await;
}

#[tokio::test(flavor = "current_thread")]
async fn preflight_outages_have_plain_detail() {
    for (error, needle) in [
        ("start", "refused to start"),
        ("timeout", "did not finish"),
        ("unreadable", "unreadable output"),
        ("pull", "could not pull"),
    ] {
        let mut f = project();
        f["preflight"] = json!({"error":error});
        let (status, body) = call("POST", UPDATE, f, "").await;
        assert_eq!(status, 503);
        assert!(body["detail"].as_str().unwrap().contains(needle));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn equivalent_port_sets_normalize_and_drift_is_actionable() {
    let mut f = project();
    f["worker"]["ports"] = json!([{"target":80,"published":"0"},{"host_ip":"::1","target":53,"protocol":"UDP","published":8053}]);
    f["resolved"]["w"]["ports"] = json!([{"host_ip":"[::1]","target":"53","protocol":"udp","published":"8053"},{"host_ip":"0.0.0.0","target":80},{"target":80}]);
    assert_eq!(call("POST", UPDATE, f.clone(), "").await.0, 200);
    f["resolved"]["w"]["ports"] = json!([]);
    f["worker"]["env_files"] = json!("/a,,/b");
    refused(f.clone(), "0.0.0.0:(random)->80/tcp, [::1]:8053->53/udp").await;
    refused(f.clone(), "would publish no host port").await;
    refused(f.clone(), "the env files /a, /b you started it with").await;
    f["resolved"]["ui"] = Value::Null;
    refused(f, "ui is missing from your compose file").await;
}

#[tokio::test(flavor = "current_thread")]
async fn proxy_checks_paths_before_resolved_services() {
    let mut f = project();
    f["ui"] = Value::Null;
    f["proxy"] = json!({});
    f["worker"]["env_files"] = json!("/outside/settings");
    refused(f.clone(), "CASHPILOT_COMPOSE_DIR=/sample").await;
    f["proxy"]["compose_dir"] = json!("/sample/");
    refused(f.clone(), "from /outside/settings, outside").await;
    f["worker"]["env_files"] = json!("/outside/settings,/outside/more");
    refused(f.clone(), "from /outside/settings, /outside/more, outside").await;
    f["worker"]["env_files"] = json!("/outside/settings");
    refused(f.clone(), "Add the settings file's full path").await;
    f["proxy"]["bind_mounts"] = json!("/outside,/sample-data");
    f["resolved"]["w"] = json!({"security_opt":["no-new-privileges=true"],"volumes":[{"type":"bind","source":"/sample-data/sub"}]});
    refused(
        f.clone(),
        "w, which asks for the host folder /sample-data/sub",
    )
    .await;
    f["resolved"]["w"]["volumes"][0]["source"] = json!("/sample-data");
    assert_eq!(call("POST", UPDATE, f.clone(), "").await.0, 200);
    // The settings file's full path is enough; its folder does not have to be listed.
    f["proxy"]["bind_mounts"] = json!("/outside/settings,/sample-data");
    assert_eq!(call("POST", UPDATE, f.clone(), "").await.0, 200);
    f["resolved"]["w"] = json!({"privileged":true,"cap_add":["CAP_SYS_ADMIN"],"pid":"host"});
    refused(f,"privileged mode, the capabilities SYS_ADMIN, the PID namespace of the host, running without no-new-privileges").await;
}

/// The socket proxy allows the browser's own filter to any container, and `docker compose` makes
/// these, so this check alone keeps it from them.
#[tokio::test(flavor = "current_thread")]
async fn no_service_of_the_project_gets_a_system_call_filter_of_its_own() {
    let mut f = project();
    f["ui"] = Value::Null;
    f["proxy"] = json!({"compose_dir": "/sample/"});
    for filter in [
        "seccomp={\"defaultAction\":\"SCMP_ACT_ERRNO\"}",
        "seccomp:/a/file.json",
    ] {
        f["resolved"]["w"] = json!({"security_opt": ["no-new-privileges=true", filter]});
        refused(f.clone(), "w, which asks for seccomp:custom").await;
    }
    f["resolved"]["w"]["security_opt"][1] = json!("seccomp=builtin");
    assert_eq!(call("POST", UPDATE, f, "").await.0, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn pending_changes_only_refuse_a_potentially_incompatible_worker() {
    let mut f = project();
    f["pending"] = json!(["move-a", "promotion-b"]);
    f["version"] = json!("3.5.0");
    f["resolved"]["w"]["image"] = json!("worker:3.4");
    refused(f.clone(), "half done (move-a, promotion-b)").await;
    f["version"] = json!("3.4.2");
    assert_eq!(call("POST", UPDATE, f.clone(), "").await.0, 200);
    f["records_unreadable"] = json!(true);
    f["resolved"]["w"]["image"] = json!("worker:v3.4.0");
    refused(f.clone(), ".proxied_moves, .proxied_tunnel_promotions").await;
    f["resolved"]["w"]["image"] = json!("worker:latest");
    assert_eq!(call("POST", UPDATE, f, "").await.0, 200);
}
