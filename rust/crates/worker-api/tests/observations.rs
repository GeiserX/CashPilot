use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use cashpilot_collectors::{self as collectors, Context, ErrorKind, Input, Response, State};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const PAYOUT: &str = "/api/payout-addresses";
const NODES: &str = "/api/node-earnings";
const HEALTH: &str = "/api/health-probes";

fn app(data: Value) -> Router {
    routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(json!({"observations":data}))))
}

async fn get(router: &Router, uri: &str, status: StatusCode) -> Value {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), status);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

fn recorded(service: Value, field: &str, reads: Vec<Value>) -> Router {
    let copies: Vec<_> = reads.into_iter().enumerate().map(|(i, read)| {
        json!({"slug": service["slug"], "status":"running", "instance":i+1, (field): read})
    }).collect();
    app(json!({"catalog":[service], "copies":copies}))
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_catalog_and_runtime_errors_are_distinct() {
    for (path, key) in [(PAYOUT, "addresses"), (NODES, "nodes"), (HEALTH, "probes")] {
        assert_eq!(
            get(&app(json!({})), path, StatusCode::OK).await,
            json!({(key):[]})
        );
        let unavailable = app(json!({"catalog":[], "runtime_error":"catalog unavailable"}));
        assert_eq!(
            get(&unavailable, path, StatusCode::SERVICE_UNAVAILABLE).await,
            json!({"detail":"catalog unavailable"})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn only_running_managed_copies_of_valid_declarations_are_listed_in_order() {
    let services: Vec<_> = ["z","a","broken","unlisted"].into_iter().map(|slug| {
        let pattern = if slug == "broken" { "no group" } else { "target=(\\w+)" };
        json!({"slug":slug, "payout":{"address_read":{"command":["recorded"],"pattern":pattern}}})
    }).collect();
    let router = app(
        json!({"catalog":services, "listings":{"unlisted":{"failure":"offline"}}, "copies":[
            {"slug":"z","status":"running","instance":2,"address_read":{"output":"target=two extra"}},
            {"slug":"a","status":"running","instance":"0","address_read":{"output":"target=only"}},
            {"slug":"z","status":"running","instance":"1","address_read":{"output":"target=one"}},
            {"slug":"a","status":"exited"}, {"slug":"a","status":"running","managed":false},
            {"slug":"a","status":"running","proxied":true}, {"slug":"unknown","status":"running"},
            {"slug":"broken","status":"running"}, {"slug":"unlisted","status":"running"}
        ]}),
    );
    assert_eq!(
        get(&router, PAYOUT, StatusCode::OK).await,
        json!({"addresses":[
            {"slug":"a","instance":1,"address":"only"},
            {"slug":"z","instance":1,"address":"one"},
            {"slug":"z","instance":2,"address":"two"}
        ]})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn command_keeps_only_the_live_capture_and_distinguishes_read_failures() {
    let fake = format!("0x{}", "aB".repeat(20));
    let service = json!({"slug":"relay","payout":{"address_read":{
        "command":["recorded"],
        "pattern":r"(?m)^[ \t]*ContactInfo[ \t][^\n]*@anon:[ \t]*(0x[0-9a-fA-F]{40})(?![0-9a-fA-F])"
    }}});
    let router = recorded(
        service,
        "address_read",
        vec![
            json!({"output":format!("#ContactInfo @anon: {fake}\nContactInfo @anon: {fake}f")}),
            json!({"output":format!(" ContactInfo @anon: {fake} "), "elapsed_ms":10000}),
            json!({"output":format!("ContactInfo @anon: {fake}"), "exit_code":1}),
            json!({"elapsed_ms":10001}),
            json!({"failure":"offline"}),
        ],
    );
    assert_eq!(
        get(&router, PAYOUT, StatusCode::OK).await,
        json!({"addresses":[
            {"slug":"relay","instance":1,"address":null},
            {"slug":"relay","instance":2,"address":fake},
            {"slug":"relay","instance":3,"address":null},
            {"slug":"relay","instance":4,"address":null,"error":"timed out"},
            {"slug":"relay","instance":5,"address":null,"error":"read failed"}
        ]})
    );
}

fn file_service() -> Value {
    json!({"slug":"minted","docker":{"critical_volumes":[{"target":"/synthetic"}]},
    "payout":{"chain":"Polygon","address_file":{
        "path":"/synthetic/record","format":"json","field":"public.value"
    }}})
}

#[tokio::test(flavor = "current_thread")]
async fn file_reader_validates_archive_limits_and_prefers_literal_dotted_fields() {
    let fake = format!("0x{}", "c".repeat(40));
    let raw = json!({"public":{"value":format!(" {fake} ")} }).to_string();
    let record =
        json!({"archive_bytes":16384,"members":1,"kind":"file","payload":format!("{raw:8192}")});
    let mut reads = vec![record.clone()];
    for (field, value) in [
        ("archive_bytes", json!(16385)),
        ("members", json!(2)),
        ("kind", json!("symlink")),
        ("payload", json!(format!("{raw:8193}"))),
        ("member_bytes", json!(8193)),
        (
            "payload",
            json!(json!({"public.value":"bad", "public":{"value":fake}}).to_string()),
        ),
        ("payload", json!("unparseable")),
        ("failure", json!("offline")),
        ("failure", json!("timeout")),
    ] {
        let mut bad = record.clone();
        bad[field] = value;
        reads.push(bad);
    }
    let result = get(
        &recorded(file_service(), "address_file", reads),
        PAYOUT,
        StatusCode::OK,
    )
    .await;
    let rows = result["addresses"].as_array().unwrap();
    assert_eq!(rows.len(), 10);
    assert_eq!(
        rows[0],
        json!({"slug":"minted","instance":1,"address":fake})
    );
    for (index, row) in rows.iter().enumerate().skip(1) {
        let error = if index == 9 {
            "timed out"
        } else {
            "unreadable"
        };
        assert_eq!(
            row,
            &json!({"slug":"minted","instance":index+1,"address":null,"error":error})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_volume_paths_are_ignored_and_command_has_precedence() {
    for path in [
        "/synthetic",
        "/synthetic-other/record",
        "/synthetic/../record",
        "record",
    ] {
        let mut svc = file_service();
        svc["payout"]["address_file"]["path"] = json!(path);
        let router = recorded(svc, "address_file", vec![json!({})]);
        assert_eq!(
            get(&router, PAYOUT, StatusCode::OK).await,
            json!({"addresses":[]})
        );
    }
    let mut svc = file_service();
    svc["payout"]["address_read"] = json!({"command":["recorded"],"pattern":"(target)"});
    let router = recorded(svc, "address_read", vec![json!({"output":"target"})]);
    assert_eq!(
        get(&router, PAYOUT, StatusCode::OK).await,
        json!({"addresses":[{"slug":"minted","instance":1,"address":"target"}]})
    );
}

fn node_service() -> Value {
    json!({"slug":"mysterium","collector":{"node_read":{
        "command":["recorded"], "node":"node=(\\w+)", "balance":"balance=(\\S+)",
        "lifetime":"lifetime=(\\S+)", "settled_net":"net=(\\S+)", "settled_fees":"fee=(\\S+)"
    }}})
}

#[tokio::test(flavor = "current_thread")]
async fn figures_require_finite_ordered_amounts_and_both_settlement_sums() {
    let mut reads = vec![
        json!({"output":"node=a balance=2 lifetime=2 net=7 fee=2 net=5 fee=1"}),
        json!({"output":"node=b balance=0 lifetime=3 net=1 fee=-1"}),
        json!({"output":"node=c balance=0 lifetime=3 net=1"}),
    ];
    for text in [
        "balance=2 lifetime=1",
        "balance=-1 lifetime=0",
        "balance=1 lifetime=inf",
        "balance=NaN lifetime=1",
        "balance=0",
    ] {
        reads.push(json!({"output":format!("node=x {text}")}));
    }
    reads.extend([
        json!({"exit_code":1,"output":"node=a balance=0 lifetime=0"}),
        json!({"failure":"timeout"}),
        json!({"failure":"offline"}),
    ]);
    let value = get(
        &recorded(node_service(), "node_read", reads),
        NODES,
        StatusCode::OK,
    )
    .await;
    let rows = value["nodes"].as_array().unwrap();
    assert_eq!(
        rows[0],
        json!({"slug":"mysterium","instance":1,"node":"a","balance":2.0,
        "lifetime":2.0,"settled_net":12.0,"settled_fees":3.0})
    );
    for row in &rows[1..3] {
        assert_eq!(row["balance"], 0.0);
        assert!(row.get("settled_net").is_none() && row.get("settled_fees").is_none());
    }
    for row in &rows[3..9] {
        assert_eq!(row["error"], "no figures in the node's answer");
        assert!(row.get("node").is_none() && row.get("balance").is_none());
    }
    assert_eq!(rows[9]["error"], "timed out");
    assert_eq!(rows[10]["error"], "read failed");
}

#[tokio::test(flavor = "current_thread")]
async fn worker_rows_drive_recorded_mysterium_collector_vectors() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../compat/collectors/fixtures/mysterium.json"
    ))
    .unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let readings = match case["id"].as_str().unwrap() {
            "deduplicate" => vec![
                "node=alpha balance=7 lifetime=7.5 net=0.875 fee=0.125",
                "node=beta balance=0.5 lifetime=3",
                "node=alpha balance=1.25 lifetime=7.5 net=0.875 fee=0.125",
            ],
            "partial" => vec!["node=alpha balance=1.25 lifetime=7.5 net=0.875 fee=0.125"],
            "zero" => vec!["node=alpha balance=0 lifetime=9"],
            "failed-reading" => vec!["incomplete"],
            "no-readings" => vec![],
            name => panic!("missing worker recording for {name}"),
        };
        let reads = readings.iter().map(|s| json!({"output":s})).collect();
        let result = get(
            &recorded(node_service(), "node_read", reads),
            NODES,
            StatusCode::OK,
        )
        .await;
        let context = Context {
            node_readings: Some(result["nodes"].as_array().unwrap().clone()),
            ..Context::default()
        };
        let step = &case["responses"][0];
        let reply = Response {
            method: step["method"].as_str().unwrap().into(),
            path_suffix: step["path_suffix"].as_str().unwrap().into(),
            status: step["status"].as_u64().unwrap() as u16,
            json: step["json"].clone(),
            text: None,
            final_path: None,
        };
        let output = collectors::parse(
            "mysterium",
            Input::new(json!({}), None, context, vec![reply]),
        )
        .unwrap();
        let want = &case["expected"];
        assert_eq!(output.balance, want["balance"].as_f64());
        assert_eq!(output.warning, want["warning"].as_bool().unwrap_or(false));
        if want["state"] == "error" {
            assert_eq!(output.error_kind, Some(ErrorKind::Unread));
        } else {
            assert_eq!(output.state, State::Reading);
            let nodes = output.nodes.unwrap();
            let expected = want["nodes"].as_array().unwrap();
            assert_eq!(nodes.len(), expected.len());
            for (node, vector) in nodes.iter().zip(expected) {
                assert_eq!(node["node"], vector["node"]);
                // The recorded cases include a fee alone. The worker requires
                // both sums, so the synthetic output also supplies net.
                for field in ["balance", "lifetime", "settled_fees"] {
                    assert_eq!(node[field].as_f64(), vector[field].as_f64());
                }
                if vector.get("settled_fees").is_some() {
                    assert_eq!(node["settled_net"], 0.875);
                }
            }
        }
    }
}

fn probe_service(slug: &str) -> Value {
    json!({"slug":slug, "docker":{"health_probe":{
        "command":["timeout","14","recorded"],
        "checks":[
            {"pattern":"failed","answered":"monitor:","means":"défaut"},
            {"pattern":"bad","items":r"\[[a-z]+\]","answered":"end","min_matches":2,"means":"items"},
            {"pattern":"x","min_matches":2,"means":"count"}
        ]
    }}})
}

#[tokio::test(flavor = "current_thread")]
async fn probe_fingerprint_partial_answers_and_all_item_rule() {
    let router = recorded(
        probe_service("relay"),
        "health_probe",
        vec![
            json!({"output":"monitor:failed [bad][bad] end xx"}),
            json!({"output":"monitor:ok [bad][good][bad] end x"}),
            json!({"output":"monitor:ok [bad] end"}),
            json!({"output":"monitor:failed [bad][bad] xx","exit_code":124}),
            json!({"output":"failed [bad][bad] end"}),
            json!({"exit_code":1}),
        ],
    );
    let canonical = concat!(
        r#"{"checks":[{"answered":"monitor:","means":"d\u00e9faut","pattern":"failed"},"#,
        r#"{"answered":"end","items":"\\[[a-z]+\\]","means":"items","min_matches":2,"pattern":"bad"},"#,
        r#"{"means":"count","min_matches":2,"pattern":"x"}],"command":["timeout","14","recorded"]}"#
    );
    let hash = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    let definition = &hash[..16];
    let result = get(&router, HEALTH, StatusCode::OK).await;
    assert_eq!(
        result,
        json!({"probes":[
            {"slug":"relay","instance":1,"definition":definition,"hits":[0,1,2],"unread":[]},
            {"slug":"relay","instance":2,"definition":definition,"hits":[],"unread":[]},
            {"slug":"relay","instance":3,"definition":definition,"hits":[],"unread":[]},
            {"slug":"relay","instance":4,"definition":definition,"hits":[0],"unread":[1,2]},
            {"slug":"relay","instance":5,"definition":definition,"hits":[1],"unread":[0]},
            {"slug":"relay","instance":6,"definition":definition,"error":"the node did not answer"}
        ]})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_declarations_do_not_create_probe_rows() {
    for (path, value) in [
        ("/command/1", json!("15")),
        ("/command/1", json!("+1")),
        ("/command/1", json!("0")),
        ("/checks/0/means", json!("  ")),
        ("/checks/0/pattern", json!("(")),
        ("/checks/1/items", json!("")),
        ("/checks/1/min_matches", json!(true)),
        ("/checks/1/min_matches", json!(0)),
        ("/checks", json!([])),
    ] {
        let mut service = probe_service("relay");
        *service["docker"]["health_probe"].pointer_mut(path).unwrap() = value;
        let router = recorded(
            service,
            "health_probe",
            vec![json!({"output":"monitor:failed"})],
        );
        assert_eq!(
            get(&router, HEALTH, StatusCode::OK).await,
            json!({"probes":[]})
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn probe_faults_report_fixed_messages_without_output() {
    let router = recorded(
        probe_service("a"),
        "health_probe",
        vec![
            json!({"failure":"offline","output":"partial"}),
            json!({"failure":"proxy"}),
            json!({"failure":"proxy","policy_stale":true}),
            json!({"busy":true}),
            json!({"elapsed_ms":15001}),
        ],
    );
    let result = get(&router, HEALTH, StatusCode::OK).await;
    let rows = result["probes"].as_array().unwrap();
    assert_eq!(rows[0]["error"], "read failed");
    assert_eq!(rows[1]["error"], "the Docker socket proxy refused the read");
    assert!(rows[2]["error"].as_str().unwrap().contains("update it"));
    assert_eq!(rows[3]["error"], "busy with earlier reads");
    assert_eq!(rows[4]["error"], "timed out");
    for row in rows {
        assert_eq!(row.as_object().unwrap().len(), 4);
        assert!(row.get("definition").is_some());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn exhausted_batch_keeps_earlier_reads_and_resumes_at_first_unreached_copy() {
    let router = recorded(
        probe_service("a"),
        "health_probe",
        vec![json!({"elapsed_ms":15000,"output":"monitor:failed end"}); 4],
    );
    let first = get(&router, HEALTH, StatusCode::OK).await;
    assert_eq!(first["probes"][0]["hits"], json!([0]));
    assert_eq!(first["probes"][1]["hits"], json!([0]));
    assert_eq!(first["probes"][2]["error"], "timed out");
    assert_eq!(first["probes"][3]["error"], "not reached in time");
    let second = get(&router, HEALTH, StatusCode::OK).await;
    assert_eq!(second["probes"][3]["instance"], 4);
    assert_eq!(second["probes"][3]["hits"], json!([0]));
    assert_eq!(second["probes"][2]["error"], "not reached in time");
}

#[tokio::test(flavor = "current_thread")]
async fn stalled_listing_yields_to_next_service_on_following_batch() {
    let router = app(json!({"catalog":[probe_service("b"),probe_service("a")],
        "listings":{"a":{"elapsed_ms":15001}},
        "copies":[{"slug":"b","status":"running","health_probe":{"output":"monitor:ok end"}}]
    }));
    assert_eq!(
        get(&router, HEALTH, StatusCode::OK).await,
        json!({"probes":[]})
    );
    let second = get(&router, HEALTH, StatusCode::OK).await;
    assert_eq!(second["probes"][0]["slug"], "b");
    assert_eq!(second["probes"][0]["hits"], json!([]));
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_required_patterns_skip_the_service_but_invalid_sums_only_skip_history() {
    for invalid in ["id", "(", ""] {
        let mut service = node_service();
        service["collector"]["node_read"]["node"] = json!(invalid);
        let router = recorded(
            service,
            "node_read",
            vec![json!({"output":"node=a balance=1 lifetime=2"})],
        );
        assert_eq!(
            get(&router, NODES, StatusCode::OK).await,
            json!({"nodes":[]})
        );
    }
    let mut service = node_service();
    service["collector"]["node_read"]["settled_fees"] = json!("(fee)=(\\S+)");
    let router = recorded(
        service,
        "node_read",
        vec![json!({"output":"node=b balance=1 lifetime=2 net=3 fee=1"})],
    );
    assert_eq!(
        get(&router, NODES, StatusCode::OK).await,
        json!({"nodes":[{"slug":"mysterium","instance":1,"node":"b","balance":1.0,"lifetime":2.0}]})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn recorded_identity_keeps_top_level_token_figures_and_combines_history() {
    let service = json!({"slug":"mysterium","collector":{"node_read":{
        "command":["recorded"],
        "node":r#""id":"([a-z]+)""#,
        "balance":r#""earnings_tokens":\{[^}]*"ether":"([0-9]+(?:\.[0-9]+)?)""#,
        "lifetime":r#""earnings_total_tokens":\{[^}]*"ether":"([0-9]+(?:\.[0-9]+)?)""#,
        "settled_net":r#""amount":([0-9]+)"#,
        "settled_fees":r#""fees":([0-9]+)"#
    }}});
    let text = concat!(
        r#"{"id":"alpha","balance":0,"earnings_tokens":{"wei":"9","ether":"1.25"},"#,
        r#""earnings_total_tokens":{"ether":"7.5"},"other":{"ether":"9.9"}}"#,
        "\n",
        r#"[{"amount":5,"fees":1},{"amount":7,"fees":2}]"#
    );
    let router = recorded(service, "node_read", vec![json!({"output":text})]);
    assert_eq!(
        get(&router, NODES, StatusCode::OK).await,
        json!({"nodes":[
            {"slug":"mysterium","instance":1,"node":"alpha","balance":1.25,
            "lifetime":7.5,"settled_net":12.0,"settled_fees":3.0}
        ]})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn probe_fingerprint_writes_floats_as_python_repr() {
    let service = json!({"slug":"relay", "docker":{"health_probe":{
        "command":["timeout","14","recorded"],
        "checks":[{"pattern":"x","means":"count"}],
        "extra":[1e-7,2.5e-7,1e-5,0.0001,0.125,1e15,1e16,1.5e300,-0.0,123456789012345678.0,5e-324]
    }}});
    let router = recorded(service, "health_probe", vec![json!({"output":"x"})]);
    // json.dumps(spec, sort_keys=True, separators=(",", ":")) on the pinned worker.
    let canonical = concat!(
        r#"{"checks":[{"means":"count","pattern":"x"}],"command":["timeout","14","recorded"],"#,
        r#""extra":[1e-07,2.5e-07,1e-05,0.0001,0.125,1000000000000000.0,1e+16,1.5e+300,-0.0,"#,
        r#"1.2345678901234568e+17,5e-324]}"#
    );
    let hash = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    let result = get(&router, HEALTH, StatusCode::OK).await;
    assert_eq!(result["probes"][0]["definition"], hash[..16]);
}
