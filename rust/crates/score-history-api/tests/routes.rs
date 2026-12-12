use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_score_history_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const SCORES: &str = "/api/ip-scores";
const REFRESH: &str = "/api/ip-scores/refresh";
const CHECKS: &str = "/api/ip-checks";

async fn send(
    app: &Router,
    role: &str,
    path: &str,
    data: &Value,
    body: Value,
    status: u16,
) -> Value {
    let mut builder = Request::builder()
        .method(if path == REFRESH { "POST" } else { "GET" })
        .uri(path)
        .header("content-type", "application/json")
        .extension(Fixture(data.clone()));
    if !role.is_empty() {
        builder = builder.extension(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), status, "{role} {path}");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn sample() -> Value {
    json!({
        "now":86401, "config":{"ip_checks":"online"},
        "workers":[{"system_info":{"egress_ip":"exit-a"}}],
        "history":{"exit-a":{
            "local":{"verdict":"fair","score":50,"ip_type":"business","reasons":["business"]},
            "combined":{"verdict":"good","score":90,"ip_type":"mobile",
                "reasons":["mobile"],"contributors":["proxycheck"]},
            "answers":{"proxycheck":{"ok":true,"at":2}}
        }}
    })
}

async fn read(app: &Router, data: &Value) -> Value {
    send(app, "owner", SCORES, data, Value::Null, 200).await["scores"]["exit-a"].clone()
}

async fn refresh(app: &Router, data: &Value) -> Value {
    send(app, "owner", REFRESH, data, json!({"ip":"exit-a"}), 200).await
}

#[tokio::test(flavor = "current_thread")]
async fn gates_precede_body_validation_and_ignore_role_in_fixture() {
    let app = routes();
    for (role, status, detail) in [
        ("", 401, "Not authenticated"),
        ("reader", 403, "Read-only token"),
        ("fleet", 403, "The fleet key only enrolls workers"),
        ("writer", 403, "Owner access required"),
    ] {
        for path in [SCORES, REFRESH, CHECKS] {
            if role == "writer" && path == SCORES {
                continue;
            }
            let error = send(
                &app,
                role,
                path,
                &json!({"role":"owner"}),
                json!({}),
                status,
            )
            .await;
            assert_eq!(error, json!({"detail":detail}));
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn membership_is_separate_from_history_and_hides_proxy_only_labels() {
    let app = routes();
    let data = json!({
        "workers":[
            {"system_info":{"egress_ip":"exit-a","egress_network_type":"hosting"}},
            {"system_info":"{\"egress_ip\":\"exit-a\",\"egress_network_type\":\"Residential\"}"},
            {"system_info":{"egress_ip":"exit-b","egress_network_type":"hosting"}},
            {"system_info":{"egress_ip":"exit-c","os":" Android "}},
            {"system_info":{"egress_ip":"exit-d","device_type":"android"}},
            {"system_info":{"egress_ip":"unapproved"}},{"system_info":"invalid"}
        ],
        "proxies":[
            {"state":{"last_exit_ip":"exit-a"}},
            {"state":{"last_exit_ip":"exit-static"}},
            {"definition":{"rotating":true},"state":{"last_exit_ip":"exit-unused","last_test_exit_ip":"exit-test"}}
        ],
        "history":{"exit-orphan":{}}
    });
    let writer = send(&app, "writer", SCORES, &data, Value::Null, 200).await;
    assert_eq!(writer["mode"], "local");
    assert_eq!(writer["scores"].as_object().unwrap().len(), 2);
    assert_eq!(writer["scores"]["exit-a"]["sources"], json!([]));
    assert_eq!(
        writer["scores"]["exit-b"]["sources"][0]["id"],
        "worker_hint"
    );
    let owner = send(&app, "owner", SCORES, &data, Value::Null, 200).await;
    assert_eq!(owner["scores"].as_object().unwrap().len(), 4);
    assert_eq!(owner["scores"]["exit-static"]["ip"], "exit-static");
    let test = send(
        &app,
        "owner",
        REFRESH,
        &data,
        json!({"ip":" exit-test "}),
        200,
    )
    .await;
    assert_eq!(owner["scores"]["exit-test"], test);
    assert_eq!(test["state"], "local_only");
    for id in [
        "exit-orphan",
        "exit-unused",
        "exit-c",
        "exit-d",
        "unapproved",
        "",
    ] {
        let error = send(&app, "owner", REFRESH, &data, json!({"ip":id}), 404).await;
        assert_eq!(
            error,
            json!({"detail":"That address is not an egress of this fleet"})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_refresh_does_not_echo_input_or_record_an_intent() {
    let app = routes();
    let empty = send(&app, "owner", REFRESH, &sample(), json!({}), 422).await;
    assert_eq!(
        empty,
        json!({"detail":[{"loc":["body","ip"],"type":"missing","msg":"Field required","input":{}}]})
    );
    for (body, kind) in [
        (Value::Null, "missing"),
        (json!({"internal":1}), "missing"),
        (json!([]), "model_attributes_type"),
        (json!({"ip":{"internal":1}}), "string_type"),
    ] {
        let error = send(&app, "owner", REFRESH, &sample(), body, 422).await;
        assert_eq!(error["detail"][0]["type"], kind);
        assert!(!error.to_string().contains("internal"));
    }
    assert_eq!(read(&app, &sample()).await["state"], "fresh");
}

#[tokio::test(flavor = "current_thread")]
async fn expired_success_still_projects_history_and_failed_newer_answers_do_not_win() {
    let app = routes();
    let mut data = sample();
    data["sources"] = json!({"ipapi_is":{"key_set":true}});
    let history = &mut data["history"]["exit-a"];
    history["answers"]["abuseipdb"] = json!({"ok":true,"at":100});
    history["answers"]["ipapi_is"] = json!({"ok":false,"at":99});
    history["combined"]["flags"] = json!({"proxy":false,"vpn":1,"internal":true});
    history["combined"]["reasons"] = json!(["mobile", "internal", "mobile"]);
    history["local_sources"] = json!({"ipsum":true,"tor_list":true,"internal":true});
    history["asn"] = json!({"number":7,"name":"network-demo","country":"ZZ","internal":true});
    let view = read(&app, &data).await;
    assert_eq!(
        view,
        json!({
            "ip":"exit-a","mode":"online","state":"fresh","score":90,"verdict":"good",
            "ip_type":"mobile","reasons":["mobile"],"checked_at":"1970-01-01T00:00:02+00:00",
            "flags":{"hosting":null,"vpn":null,"proxy":false,"tor":null,"abuse":null},
            "asn":{"number":7,"name":"network-demo","country":"ZZ"},
            "sources":[
                {"id":"local_asn","ok":true,"checked_at":null},
                {"id":"tor_list","ok":true,"checked_at":null},
                {"id":"ipsum","ok":true,"checked_at":null},
                {"id":"proxycheck","ok":true,"checked_at":"1970-01-01T00:00:02+00:00"},
                {"id":"ipapi_is","ok":false,"checked_at":"1970-01-01T00:01:39+00:00"}
            ]
        })
    );
    data["now"] = json!(86402);
    let stale = read(&app, &data).await;
    assert_eq!(stale["state"], "local_only");
    assert_eq!(stale["score"], 90);
    data["history"]["exit-a"]["queued"] = json!(true);
    assert_eq!(read(&app, &data).await["state"], "pending");
    data["history"]["exit-a"]["queued"] = json!(false);
    data["custom_enabled"] = json!(true);
    data["history"]["exit-a"]["answers"]["custom_url"] = json!({"ok":true});
    let custom = read(&app, &data).await;
    assert_eq!(custom["state"], "fresh");
    assert_eq!(custom["checked_at"], stale["checked_at"]);
}

#[tokio::test(flavor = "current_thread")]
async fn disabled_contributors_and_modes_suppress_remote_facts() {
    let app = routes();
    let mut data = sample();
    data["history"]["exit-a"]["combined"]["contributors"] = json!(["ipapi_is"]);
    data["history"]["exit-a"]["answers"]["ipapi_is"] = json!({"ok":true,"at":50});
    assert_eq!(read(&app, &data).await["score"], 50);
    data["sources"] = json!({"ipapi_is":{"key_set":true}});
    assert_eq!(read(&app, &data).await["score"], 90);
    data["mode_override"] = json!(" Local ");
    let local = refresh(&app, &data).await;
    assert_eq!(local["state"], "local_only");
    assert_eq!(local["sources"], json!([]));
    assert_eq!(local["score"], 50);
    data["mode_override"] = json!("OFF");
    let off = refresh(&app, &data).await;
    assert_eq!(
        off,
        json!({"ip":"exit-a","mode":"off","state":"off","score":null,
        "ip_type":"unknown","verdict":"unknown","reasons":[],"sources":[],"asn":null,"checked_at":null,
        "flags":{"hosting":null,"vpn":null,"proxy":null,"tor":null,"abuse":null}})
    );
    data["mode_override"] = json!("invalid");
    assert_eq!(read(&app, &data).await["state"], "fresh");
}

#[tokio::test(flavor = "current_thread")]
async fn refresh_is_shared_only_within_a_router_and_force_has_a_cooldown() {
    let app = routes();
    let mut data = sample();
    let before = read(&app, &data).await;
    let mut pending = refresh(&app, &data).await;
    assert_eq!(pending["state"], "pending");
    assert_eq!(read(&app.clone(), &data).await, pending);
    pending["state"] = json!("fresh");
    assert_eq!(pending, before);
    assert_eq!(read(&routes(), &data).await, before);
    data["history"]["exit-a"]["settled_at"] = json!(86402);
    data["history"]["exit-a"]["answers"]["proxycheck"]["at"] = json!(86402);
    data["now"] = json!(87000);
    assert_eq!(refresh(&app, &data).await["state"], "fresh");
    data["now"] = json!(87001);
    assert_eq!(refresh(&app, &data).await["state"], "pending");
}

#[tokio::test(flavor = "current_thread")]
async fn refresh_respects_pauses_daily_caps_and_failed_retries() {
    let mut data = sample();
    data["sources"] = json!({"proxycheck":{"day":"1970-01-02","used":80}});
    assert_eq!(refresh(&routes(), &data).await["state"], "fresh");
    data["sources"]["proxycheck"] = json!({"paused_until":86402});
    assert_eq!(refresh(&routes(), &data).await["state"], "fresh");
    data["sources"]["proxycheck"] = json!({"day":"1970-01-01","used":80});
    assert_eq!(refresh(&routes(), &data).await["state"], "pending");
    data["history"]["exit-a"]["answers"]["proxycheck"] =
        json!({"ok":true,"at":1,"fails":1,"next_at":86402});
    assert_eq!(refresh(&routes(), &data).await["state"], "local_only");
    data["now"] = json!(86402);
    assert_eq!(refresh(&routes(), &data).await["state"], "pending");
}

#[tokio::test(flavor = "current_thread")]
async fn checks_derive_age_daily_use_and_caps_in_catalog_order() {
    let input = json!({
        "mode_override":" ONLINE ","config":{"ip_checks":"off"},"now":86450,
        "custom_enabled":true,
        "sources":{
            "proxycheck":{"used":42,"day":"1970-01-01","paused_until":86449},
            "ipapi_is":{"key_set":true,"used":7,"day":"1970-01-02","paused_until":86460}
        },
        "lists":{"vpn":{"modified_at":86000,"rows":10}},
        "network_table":{"download_enabled":true,"modified_at":86400}
    });
    let view = send(&routes(), "owner", CHECKS, &input, Value::Null, 200).await;
    assert_eq!(view["mode"], "online");
    assert_eq!(view["mode_from_env"], true);
    assert_eq!(view["custom_host"], "source-custom");
    assert_eq!(
        view["sources"],
        json!([
            {"id":"proxycheck","host":"source-proxycheck","key_set":false,"key_required":false,"daily_cap":80,"used_today":0,"paused_for":0},
            {"id":"ipapi_is","host":"source-ipapi_is","key_set":true,"key_required":true,"daily_cap":800,"used_today":7,"paused_for":10},
            {"id":"abuseipdb","host":"source-abuseipdb","key_set":false,"key_required":true,"daily_cap":0,"used_today":0,"paused_for":0}
        ])
    );
    assert_eq!(view["lists"].as_array().unwrap().len(), 8);
    assert_eq!(
        view["lists"][0],
        json!({"id":"dc","source":"dc_list","present":false,"rows":null,"age_seconds":null})
    );
    assert_eq!(
        view["lists"][2],
        json!({"id":"vpn","source":"dc_list","present":true,"rows":10,"age_seconds":450})
    );
    assert_eq!(
        view["network_table"],
        json!({"present":true,"age_seconds":50,"rows":null,"download_enabled":true})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn replay_readme_examples() {
    let block = include_str!("../README.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let examples: Vec<Value> = serde_json::from_str(block).unwrap();
    assert_eq!(examples.len(), 2);
    let app = routes();
    for case in examples {
        let path = case["path"].as_str().unwrap();
        assert_eq!(case["method"], if path == REFRESH { "POST" } else { "GET" });
        assert_eq!(case["caller"]["uid"], 1);
        let actual = send(
            &app,
            case["caller"]["role"].as_str().unwrap(),
            path,
            &case["fixture"],
            case["body"].clone(),
            case["status"].as_u64().unwrap() as u16,
        )
        .await;
        assert_eq!(actual, case["expected"]);
    }
}
