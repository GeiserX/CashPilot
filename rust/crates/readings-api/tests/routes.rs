use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_readings_api::{Caller, Fixture, Memory, routes, routes_with_memory};
use serde_json::{Value, json};
use tower::ServiceExt;

const EARNINGS: &str = "/api/earnings";
const RATES: &str = "/api/exchange-rates";
const NODES: &str = "/api/services/demo/per-node-earnings";
const PRODUCER: &str = "/api/services/demo/producer-state";
const DONE: &str = "/api/reminders/tax-export/done";

async fn call(app: &Router, path: &str, role: &str, data: Value, status: u16) -> Value {
    let mut request = Request::builder()
        .method(if path == DONE { "POST" } else { "GET" })
        .uri(path)
        .extension(Fixture(data));
    if !role.is_empty() {
        request = request.extension(Caller {
            uid: 7,
            role: role.into(),
        });
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), status, "{role} {path}");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn role_guards_precede_catalog_and_store_access() {
    let memory = Memory::default();
    let app = routes_with_memory(memory.clone());
    for path in [EARNINGS, RATES, PRODUCER, NODES, DONE] {
        for (role, status, detail) in [
            ("", 401, "Not authenticated"),
            ("fleet", 403, "The fleet key only enrolls workers"),
            ("reader", 403, "Read-only token"),
        ] {
            assert_eq!(
                call(&app, path, role, json!({}), status).await,
                json!({"detail":detail})
            );
        }
    }
    for role in ["viewer", "writer"] {
        for path in [NODES, DONE] {
            assert_eq!(
                call(&app, path, role, json!({}), 403).await["detail"],
                "Owner access required"
            );
        }
    }
    assert!(memory.reminder().audit.is_empty());
    assert_eq!(memory.reminder().done_on, None);
}

#[tokio::test]
async fn native_closes_choose_max_date_then_id_across_sources() {
    let app = routes();
    assert_eq!(
        call(&app, EARNINGS, "viewer", json!({}), 200).await,
        json!([])
    );
    let rows = json!({"earnings":[
        {"platform":"z","balance":0,"date":"2027-01-01"},
        {"platform":"a","balance":12.8125,"id":5,"source":"pc","currency":"MYST","date":"2027-01-02"},
        {"platform":"a","balance":99,"id":4,"source":"server","currency":"USD","date":"2027-01-02","fx_rate_usd":1},
        {"platform":"a","balance":25,"id":6,"source":"pc","date":"2027-01-01"},
        {"platform":"missing","date":"2027-01-01","balance":null}
    ]});
    assert_eq!(
        call(&app, EARNINGS, "writer", rows, 200).await,
        json!([
            {"platform":"a","balance":12.8125,"currency":"MYST","date":"2027-01-02","fx_rate_usd":null},
            {"platform":"z","balance":0,"currency":"USD","date":"2027-01-01","fx_rate_usd":null}
        ])
    );
}

#[tokio::test]
async fn stale_cache_keeps_quotes_and_reports_the_older_timestamp() {
    let app = routes();
    let data = json!({"now":5000,"rates":{"fiat":{"EUR":0.93},"crypto_usd":{"MYST":0.2},
        "fiat_updated":3200,"crypto_updated":3199.99}});
    assert_eq!(
        call(&app, RATES, "viewer", data, 200).await,
        json!({
            "fiat":{"USD":1.0,"EUR":0.93},"crypto_usd":{"MYST":0.2},
            "stale":true,"fiat_stale":false,"crypto_stale":true,"last_updated":3199.99
        })
    );
    assert_eq!(
        call(&app, RATES, "viewer", json!({}), 200).await,
        json!({
            "fiat":{"USD":1.0},"crypto_usd":{},"stale":true,
            "fiat_stale":true,"crypto_stale":true,"last_updated":0
        })
    );
}

#[tokio::test]
async fn catalog_drives_native_node_breakdown_and_batch_failure_is_empty() {
    let app = routes();
    let mut data = json!({"services":{"demo":{"collector":{"per_node_earnings":true}}},
    "per_node":{"demo":{"available":true,"nodes":[
        {"name":null,"identity":"example","localIp":"192.0.2.1","nodeStatus":{"online":true},
         "country":{"code":"ES"},"earnings":[{"etherAmount":"1.0000007"},{"etherAmount":2}],
         "lifetimeEarnings":{"totalEther":"12.5","settledEther":"12","unsettledEther":0.5}}
    ]}}});
    assert_eq!(
        call(&app, NODES, "owner", data.clone(), 200).await,
        json!([{
            "identity":"example","name":"","local_ip":"192.0.2.1","country":"ES","online":true,"version":"",
            "earnings_myst":3.000001,"lifetime_myst":12.5,"lifetime_settled_myst":12.0,"lifetime_unsettled_myst":0.5
        }])
    );
    for (pointer, value) in [
        ("/services/demo", json!(null)),
        ("/services/demo/collector/per_node_earnings", json!(false)),
        ("/per_node/demo/available", json!(false)),
    ] {
        let mut absent = data.clone();
        *absent.pointer_mut(pointer).unwrap() = value;
        assert_eq!(call(&app, NODES, "owner", absent, 200).await, json!([]));
    }
    data["per_node"]["demo"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"earnings":[{"etherAmount":"bad"}]}));
    assert_eq!(call(&app, NODES, "owner", data, 200).await, json!([]));
}

fn running() -> Value {
    json!({"now":691200, "services":{"demo":{"has_collector":true}},
        "containers":[{"slug":"demo","status":"RUNNING","_worker_id":1}],
        "earnings":[{"platform":"demo","date":"1970-01-02","balance":9.0,"currency":"MYST","fx_rate_usd":0.2,"earned":12.0}]})
}

#[tokio::test]
async fn single_unpriced_and_expired_readings_do_not_imply_idle() {
    let app = routes();
    let mut data = running();
    assert_eq!(
        call(&app, PRODUCER, "viewer", data.clone(), 200).await["state"],
        "unknown"
    );
    data["earnings"].as_array_mut().unwrap().push(json!({
        "platform":"demo","date":"1970-01-09","currency":"MYST","balance":1.0,"earned":13.0
    }));
    for (pointer, value, state) in [
        ("/earnings/1/fx_rate_usd", json!(null), "unknown"),
        ("/earnings/1/fx_rate_usd", json!(0.1), "producing"),
        ("/earnings/1/earned", json!(12.0), "idle"),
        ("/earnings/1/source", json!("desktop"), "idle"),
        ("/earnings/0/date", json!("1970-01-01"), "unknown"),
    ] {
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        data.pointer_mut(parent).unwrap()[key] = value;
        assert_eq!(
            call(&app, PRODUCER, "viewer", data.clone(), 200).await["state"],
            state
        );
    }
}

#[tokio::test]
async fn producer_errors_and_absent_inventory_are_distinct() {
    let app = routes();
    let invalid = format!("{PRODUCER}?worker_id=bad");
    assert_eq!(
        call(&app, &invalid, "viewer", json!({}), 422).await,
        json!({"detail":[{
            "loc":["query","worker_id"],"type":"int_parsing",
            "msg":"Input should be a valid integer, unable to parse string as an integer"
        }]})
    );
    assert_eq!(
        call(&app, PRODUCER, "viewer", json!({}), 404).await["detail"],
        "Unknown service 'demo'"
    );
    for (containers, reason) in [
        (
            Value::Null,
            "Could not determine whether the container is running, so nothing here is judged.",
        ),
        (
            json!([]),
            "The container is not running, so there is nothing to judge.",
        ),
    ] {
        let mut data = running();
        data["containers"] = containers;
        assert_eq!(
            call(&app, PRODUCER, "viewer", data, 200).await,
            json!({"slug":"demo","state":"unknown","reasons":[reason],"log_hits":[]})
        );
    }
}

#[tokio::test]
async fn scoped_hints_precede_tail_and_address_reasons() {
    let app = routes();
    let mut data = running();
    data["services"]["demo"]["docker"] = json!({"health_signals":[
        {"pattern":"["},{"pattern":"issue","window_hours":1},
        {"pattern":"issue","state":"account_disabled"},{"pattern":"i.sue","means":" inspect "}
    ]});
    data["containers"].as_array_mut().unwrap().push(json!({
        "service":"demo","status":"running","instance":2,"_worker_id":2,"_node":"second","advertised_address":"example.test:123"
    }));
    data["egress"] = json!({"2":"8.8.8.8"});
    data["resolved"] = json!({"example.test":["10.0.0.1"]});
    data["logs"] = json!({"2":{"demo":"ISSUE"}});
    data["windowed_hints"] = json!([
        {"slug":"demo","worker_id":2,"instance":1,"hints":["stopped"]},
        {"slug":"demo","worker_id":2,"instance":2,"hints":["probe"]}
    ]);
    let path = format!("{PRODUCER}?worker_id=1&worker_id=2.0");
    let result = call(&app, &path, "writer", data.clone(), 200).await;
    assert_eq!(result["state"], "failing");
    assert_eq!(
        result["log_hits"],
        json!([
            {"pattern":"","means":"probe","state":"failing"},
            {"pattern":"i.sue","means":"inspect","state":"failing"}
        ])
    );
    let reason = result["reasons"][2].as_str().unwrap();
    assert!(reason.starts_with("On second: "));
    assert!(reason.contains("only non-public addresses"));
    assert!(!reason.contains("10.0.0.1"));
    let path = format!("{PRODUCER}?worker_id=1");
    assert_eq!(
        call(&app, &path, "writer", data, 200).await["state"],
        "unknown"
    );
}

#[tokio::test]
async fn router_clones_share_counter_samples_and_resets_lose_the_baseline() {
    let app = routes();
    let mut data = running();
    data["services"]["demo"]["has_collector"] = json!(false);
    for (time, bytes, traffic, state) in [
        (0, 0, "unknown", "unknown"),
        (5, 0, "silent", "idle"),
        (10, 10, "moving", "unknown"),
        (20, 1, "unknown", "unknown"),
        (1000, 10, "unknown", "unknown"),
    ] {
        data["monotonic"] = json!(time);
        data["containers"][0]["net_rx_bytes"] = json!(bytes);
        let result = call(&app, PRODUCER, "viewer", data.clone(), 200).await;
        assert_eq!(result["traffic"], traffic);
        assert_eq!(result["state"], state);
    }
}

#[tokio::test]
async fn owner_dismissal_uses_local_date_and_records_each_write() {
    let memory = Memory::default();
    let app = routes_with_memory(memory.clone());
    for date in ["2027-01-10", "2027-01-11"] {
        let result = call(&app, DONE, "owner", json!({"obligations_today":date}), 200).await;
        assert_eq!(result, json!({"done_on":date}));
    }
    let saved = memory.reminder();
    assert_eq!(saved.done_on.as_deref(), Some("2027-01-11"));
    assert_eq!(saved.audit.len(), 2);
    assert_eq!(
        saved.audit[0],
        json!({"action":"tax_reminder_done","target":"tax_export_reminder_done",
        "result":"ok","actor":{"uid":7,"role":"owner"},"detail":"2027-01-10"})
    );
}
