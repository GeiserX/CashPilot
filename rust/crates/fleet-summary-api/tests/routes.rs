use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_fleet_summary_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(path: &str, role: Option<&str>, fixture: Value, expected: u16) -> Value {
    let mut req = Request::get(path)
        .extension(Fixture(fixture))
        .body(Body::empty())
        .unwrap();
    if let Some(role) = role {
        req.extensions_mut().insert(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    let response = routes().oneshot(req).await.unwrap();
    assert_eq!(response.status().as_u16(), expected, "{path}");
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

async fn get(path: &str, fixture: Value) -> Value {
    request(path, Some("viewer"), fixture, 200).await
}

#[tokio::test]
async fn guards_ignore_fixture_role_and_only_summary_allows_reader() {
    for path in [
        "/api/fleet/summary",
        "/api/fleet/economics",
        "/api/usage",
        "/api/fleet/egress-groups",
        "/api/fleet/isolation-guide",
    ] {
        assert_eq!(
            request(path, None, json!({"role":"owner"}), 401).await["detail"],
            "Not authenticated"
        );
        assert_eq!(
            request(path, Some("fleet"), json!({}), 403).await["detail"],
            "The fleet key only enrolls workers"
        );
        if path != "/api/fleet/summary" {
            assert_eq!(
                request(path, Some("reader"), json!({}), 403).await["detail"],
                "Read-only token"
            );
        }
    }
    let req = Request::post("/api/usage").body(Body::empty()).unwrap();
    assert_eq!(routes().oneshot(req).await.unwrap().status(), 405);
}

#[tokio::test]
async fn invalid_scalars_are_collected_before_the_handler() {
    let out = request("/api/usage?worker_id=abc&days=2.5", None, json!({}), 422).await;
    assert_eq!(out["detail"][0]["loc"], json!(["query", "days"]));
    assert_eq!(out["detail"][1]["input"], "abc");
    let out = request(
        "/api/fleet/egress-groups?check_ip_quality=maybe",
        Some("owner"),
        json!({}),
        422,
    )
    .await;
    assert_eq!(out["detail"][0]["type"], "bool_parsing");
}

#[tokio::test]
async fn summary_keeps_online_lockout_and_offline_counts_separate() {
    let out=request("/api/fleet/summary",Some("reader"),json!({"now":86401,"workers":[
        {"id":1,"status":"online","key_issued_at":"1970-01-01 00:00:00","containers":"[{\"status\":\"running\"}]"},
        {"id":2,"status":"offline","key_issued_at":0,"containers":[{},{}]},
        {"id":3,"status":"offline","key_issued_at":1,"containers":[{}]},
        {"id":4,"status":"offline","key_issued_at":"bad"},
        {"id":5,"status":"online","system_info":"{\"os\":\" Android \"}","apps":[{"running":true},{"running":null}],"containers":[{}]}
    ]}),200).await;
    assert_eq!(
        out,
        json!({"total_workers":5,"online_workers":2,"running_containers":2,"total_containers":3,
        "unreachable_workers":2,"unreachable_containers":1,"locked_out_workers":2,"locked_out_containers":2})
    );
}

#[tokio::test]
async fn usage_merges_before_weighting_and_preserves_gaps_and_floors() {
    let fixture = json!({"now":43201,"workers":[{"id":1,"name":"Zulu"},{"id":2,"name":"alpha"},
    {"id":3,"name":"phone","system_info":{"os":"Android"}}],"services":[{"slug":"new","name":"New service"}],
    "usage_hourly":[
        {"worker_id":1,"hour":25200,"container":"a","slug":"new","beats":1,"cpu_sum":30,"cpu_n":1,"mem_sum":20,"mem_n":1,"rx_bytes":120,"tx_bytes":0,"net_seconds":20},
        {"worker_id":1,"hour":21600,"container":"a","slug":"old","beats":1,"cpu_sum":10,"cpu_n":1,"mem_sum":30,"mem_n":1,"rx_bytes":60,"tx_bytes":0,"net_seconds":10},
        {"worker_id":1,"hour":21600,"container":"b","slug":"b","beats":1,"cpu_sum":10,"cpu_n":1,"mem_n":0,"no_counters":1}
    ]});
    let out = get(
        "/api/usage?days=1&days=45&worker_id=3&container=missing",
        fixture.clone(),
    )
    .await;
    assert_eq!(out["days"], 30);
    assert_eq!(out["hours"].as_array().unwrap().len(), 120);
    assert_eq!(out["hours"][118], 21600);
    assert_eq!(out["servers"].as_array().unwrap().len(), 2);
    assert_eq!(out["servers"][0]["worker_id"], 2);
    assert_eq!(out["servers"][1]["containers"][0]["service"], "New service");
    assert_eq!(out["worker_id"], 1);
    assert!(out["container"].is_null());
    let series = &out["series"];
    assert_eq!(series["cpu_percent"][118], 25.0);
    assert_eq!(series["memory_mb"][118], 25.0);
    assert_eq!(series["memory_partial"][118], true);
    assert_eq!(series["cpu_partial"][118], false);
    assert_eq!(series["traffic_partial"][118], true);
    assert_eq!(series["rx_bytes"][118], 180);
    assert_eq!(series["rx_rate"][118], 6.0);
    assert_eq!(series["tx_rate"][118], 0.0);
    for values in series.as_object().unwrap().values() {
        assert_eq!(values.as_array().unwrap().len(), 120);
        assert!(values[119].is_null());
    }
    let single = get("/api/usage?days=0&container=a", fixture).await;
    assert_eq!(single["days"], 1);
    assert_eq!(single["step"], 3600);
    assert_eq!(single["series"]["cpu_percent"][18], 30.0);
    assert_eq!(single["series"]["traffic_partial"][18], false);
    let empty = get("/api/usage", json!({})).await;
    assert!(empty["worker_id"].is_null());
    assert_eq!(empty["hours"].as_array().unwrap().len(), 168);
}

#[tokio::test]
async fn groups_order_and_phone_exclusions_are_independent_of_scoring() {
    let fixture = json!({"workers":[
        {"id":1,"system_info":{"egress_ip":"exit-b","egress_network_type":"hosting","os":"Android"}},
        {"id":2,"system_info":{"egress_ip":"exit-a","os":"Android"}},
        {"id":3,"system_info":{"egress_ip":"exit-b","egress_network_type":"residential"}},
        {"id":4},{"id":5,"system_info":{"egress_ip":"invalid"}},
        {"id":6,"system_info":{"egress_ip":"exit-c"}}
    ],"egress_signals":{"exit-c":{"in":{"tor":true}}}});
    let out = get(
        "/api/fleet/egress-groups?check_ip_quality=YES",
        fixture.clone(),
    )
    .await;
    assert_eq!(out["shared_groups"], 1);
    assert_eq!(out["undetermined"], 2);
    let groups = &out["groups"];
    assert_eq!(groups[0]["network_type"], "unknown");
    assert_eq!(groups[0]["ip_score"]["score"], 100);
    assert_eq!(
        groups[0]["workers"][0],
        json!({"id":1,"name":null,"client_id":null})
    );
    assert_eq!(groups[1]["egress_ip"], "exit-a");
    assert!(groups[1]["ip_score"].is_null());
    assert_eq!(groups[2]["ip_score"]["reasons"], json!(["tor_exit"]));
    assert_eq!(groups[2]["ip_quality"]["ip_type"], "proxy");
    assert_eq!(groups[3]["shared"], false);
    assert!(groups[3]["egress_ip"].is_null());
    let mut off = fixture;
    off["config"] = json!({"ip_checks":"off"});
    let out = get("/api/fleet/egress-groups", off).await;
    assert_eq!(out["groups"][0]["ip_score"]["state"], "off");
    assert_eq!(out["groups"][2]["ip_quality"]["checked"], false);
}

#[tokio::test]
async fn cached_observations_respect_mode_and_freshness() {
    let mut fixture = json!({"now":100000,"workers":[{"id":1,"system_info":{"egress_ip":"exit-a"}}],
        "egress_signals":{"exit-a":{"answers":[{"id":"custom_url","at":99999,"ok":true,"data":{"type":"mobile","risk":34}}]}}});
    let local = get("/api/fleet/egress-groups", fixture.clone()).await;
    assert_eq!(
        local["groups"][0]["ip_score"]["reasons"],
        json!(["no_data"])
    );
    fixture["config"] = json!({"ip_checks":"online"});
    let cached = get("/api/fleet/egress-groups", fixture).await;
    assert_eq!(cached["groups"][0]["ip_score"]["state"], "fresh");
    assert_eq!(cached["groups"][0]["ip_score"]["verdict"], "fair");
    assert_eq!(
        cached["groups"][0]["ip_score"]["reasons"],
        json!(["mobile", "high_risk"])
    );
}

#[tokio::test]
async fn isolation_uses_catalog_order_and_registered_collector_arguments() {
    let out=get("/api/fleet/isolation-guide",json!({"services":[
        {"slug":"manual","docker":{"image":""}},{"slug":"z","docker":{"image":"i","ports":["0:99","bad"]}},{"slug":"a","docker":{"image":"i","env":[{"key":"URL"}]}},
        {"slug":"host","docker":{"image":"i","network_mode":" HOST ","ports":["90:90"]}},
        {"slug":"bridge","docker":{"image":"i","ports":["123:456/udp"],"udp_port_range":{"env":"RANGE"},"env":[{"key":"RANGE","default":"70:80"}]}}
    ],"collector_args":{"bridge":["?dashboard_url","other"]}})).await;
    assert_eq!(out["isolatable"], json!(["z", "a"]));
    assert!(!out.to_string().contains("manual"), "it has no image");
    assert_eq!(
        out["not_isolatable"][0]["exceptions"][0]["kind"],
        "host_network"
    );
    let needed = &out["needs_exceptions"][0];
    assert_eq!(needed["exceptions"].as_array().unwrap().len(), 3);
    assert_eq!(needed["exceptions"][2]["kind"], "collector_reachability");
    assert!(
        needed["exceptions"][2]["detail"]
            .as_str()
            .unwrap()
            .contains("(dashboard_url)")
    );
    assert_eq!(needed["blocked_destinations"], out["blocked_destinations"]);
    assert!(
        out["compose_snippet"]
            .as_str()
            .unwrap()
            .contains("cp-isolated")
    );
}

#[tokio::test]
async fn a_single_counter_can_supply_a_rate_but_not_a_pair_of_byte_totals() {
    let out = get(
        "/api/usage?days=1",
        json!({
            "now": 3600, "workers":[{"id":1}],
            "usage_hourly":[{"worker_id":1,"hour":3600,"container":"partial","beats":2,
                "cpu_n":1,"cpu_sum":0.0,"mem_n":0,"rx_bytes":6,"net_seconds":3}]
        }),
    )
    .await;
    let series = &out["series"];
    assert_eq!(series["cpu_percent"][23], 0.0);
    assert_eq!(series["cpu_partial"][23], true);
    assert!(series["memory_mb"][23].is_null());
    assert_eq!(series["rx_rate"][23], 2.0);
    assert!(series["tx_rate"][23].is_null());
    assert!(series["rx_bytes"][23].is_null());
    assert!(series["tx_bytes"][23].is_null());
    assert_eq!(series["traffic_partial"][23], true);
}
