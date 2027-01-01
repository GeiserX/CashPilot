use std::collections::{BTreeMap, BTreeSet};

use cashpilot_collectors::{Context, ErrorKind, Input, Response, State, parse};
use serde_json::json;

fn get_json(path: &str, status: u16, body: serde_json::Value) -> Response {
    Response {
        method: "GET".into(),
        path_suffix: path.into(),
        status,
        json: body,
        text: None,
        final_path: None,
    }
}

fn get_text(path: &str, status: u16, text: &str) -> Response {
    Response {
        method: "GET".into(),
        path_suffix: path.into(),
        status,
        json: serde_json::Value::Null,
        text: Some(text.into()),
        final_path: None,
    }
}

const STORJ_NEVER: &str = "No satellite has EVER successfully reached this node — it is being counted offline. \
    Check that the advertised ADDRESS matches your current public IP (prefer a DDNS hostname) and that port \
    28967 TCP+UDP is forwarded.";
const STORJ_QUIC: &str = "QUIC is misconfigured: UDP on port 28967 is not reaching the node. TCP transfers still \
    work, but forward UDP 28967 too for full performance.";

/// What the owner reads about Storj nodes whose `/api/sno/` gave these answers at 12:00 UTC.
fn storj_says(urls: &str, nodes: &[serde_json::Value]) -> Option<String> {
    let mut responses = Vec::new();
    for node in nodes {
        responses.push(get_json(
            "/api/sno/estimated-payout",
            200,
            json!({"estimatedPayout": 250}),
        ));
        responses.push(get_json("/api/sno/", 200, node.clone()));
    }
    let out = parse(
        "storj",
        Input::new(
            json!({"api_url": urls}),
            Some(1_797_595_200), // 2026-12-18T12:00:00Z
            Context::default(),
            responses,
        ),
    )
    .unwrap();
    assert_eq!(out.balance, Some(2.5 * nodes.len() as f64));
    assert_eq!(out.warning, out.warning_message.is_some());
    out.warning_message
}

#[test]
fn a_storj_node_in_trouble_says_why() {
    let stale = |hours: u32, ping: &str| {
        format!(
            "No satellite has reached this node for {hours}h (last ping {ping}) — it is being counted \
             offline. Check the advertised ADDRESS and that port 28967 TCP+UDP is forwarded."
        )
    };
    let never = "0001-01-01T00:00:00Z";
    for (node, want) in [
        (json!({"lastPinged": never}), Some(STORJ_NEVER.to_owned())),
        (
            json!({"lastPinged": never, "startedAt": "2026-12-18T11:44:59Z"}),
            Some(STORJ_NEVER.to_owned()),
        ),
        (
            json!({"lastPinged": "2026-12-18T05:00:00.45559978Z", "quicStatus": "OK"}),
            Some(stale(7, "2026-12-18T05:00:00+00:00")),
        ),
        (
            json!({"lastPinged": "2026-12-18T07:00:00.25180728+02:00"}),
            Some(stale(7, "2026-12-18T07:00:00+02:00")),
        ),
        (
            json!({"lastPinged": "2026-12-18T05:00:00", "quicStatus": "Misconfigured"}),
            Some(format!(
                "{} {STORJ_QUIC}",
                stale(7, "2026-12-18T05:00:00+00:00")
            )),
        ),
        // No claim about the ping: a young node, a date without a time, no time at all. QUIC
        // is still named.
        (
            json!({"lastPinged": never, "startedAt": "2026-12-18T11:45:01Z",
                   "quicStatus": "Misconfigured"}),
            Some(STORJ_QUIC.to_owned()),
        ),
        (
            json!({"lastPinged": "2026-12-10", "quicStatus": "Misconfigured"}),
            Some(STORJ_QUIC.to_owned()),
        ),
        (
            json!({"quicStatus": "Misconfigured"}),
            Some(STORJ_QUIC.to_owned()),
        ),
        // Nothing wrong.
        (
            json!({"lastPinged": never, "startedAt": "2026-12-18T11:45:01Z"}),
            None,
        ),
        (json!({"lastPinged": "2026-12-10"}), None),
        (
            json!({"lastPinged": "2026-12-18T09:00:01Z", "quicStatus": "Refreshing"}),
            None,
        ),
        (json!({}), None),
    ] {
        let case = node.to_string();
        assert_eq!(storj_says("http://a:14002", &[node]), want, "{case}");
    }

    // With several nodes, the sentence names the one in trouble.
    let (good, bad) = (json!({"quicStatus": "OK"}), json!({"lastPinged": never}));
    assert_eq!(
        storj_says("http://a:14002, http://b:14002/", &[good, bad]),
        Some(format!("Node http://b:14002: {STORJ_NEVER}"))
    );
}

#[test]
fn mystnodes_explanations_and_node_metadata() {
    // Missed known node on unreached worker + never-read online node + worker_id/account_id kept.
    let ctx = Context {
        node_readings: Some(vec![json!({
            "node": "0xaaa",
            "balance": 1.25,
            "lifetime": 5.0,
            "worker_id": 7,
            "account_id": "11111111-1111-4111-8111-111111111111"
        })]),
        unreached_workers: vec!["box-2".into()],
        node_readers: BTreeMap::from([("0xbbb".into(), "box-2".into())]),
        known_nodes: BTreeSet::from(["0xbbb".into()]),
        workers_settling: false,
        ..Context::default()
    };
    let input = Input::new(
        json!({}),
        None,
        ctx,
        vec![get_json(
            "/api/v2/node",
            200,
            json!({
                "nodes": [
                    {"identity": "0xaaa", "nodeStatus": {"online": true}},
                    {"identity": "0xbbb", "nodeStatus": {"online": true}},
                    {"identity": "0xccc", "nodeStatus": {"online": true}}
                ]
            }),
        )],
    );
    let out = parse("mysterium", input).unwrap();
    assert_eq!(out.state, State::Reading);
    assert!(out.warning);
    let warn = out.warning_message.as_deref().unwrap();
    assert!(warn.contains("CashPilotClub couldn't reach worker box-2 to read node 0xbbb"));
    assert!(
        warn.contains("1 online node on your MystNodes account ran on no CashPilotClub worker")
    );
    assert!(warn.contains("0xccc"));
    let nodes = out.nodes.unwrap();
    assert_eq!(nodes[0]["worker_id"], json!(7));
    assert_eq!(
        nodes[0]["account_id"],
        json!("11111111-1111-4111-8111-111111111111")
    );

    // Settling suppresses never-read online node warning.
    let settling_ctx = Context {
        node_readings: Some(vec![
            json!({"node": "0xaaa", "balance": 1.0, "lifetime": 2.0}),
        ]),
        workers_settling: true,
        ..Context::default()
    };
    let settling_out = parse(
        "mysterium",
        Input::new(
            json!({}),
            None,
            settling_ctx,
            vec![get_json(
                "/api/v2/node",
                200,
                json!({
                    "nodes": [
                        {"identity": "0xaaa", "nodeStatus": {"online": true}},
                        {"identity": "0xccc", "nodeStatus": {"online": true}}
                    ]
                }),
            )],
        ),
    )
    .unwrap();
    assert!(!settling_out.warning);
    assert!(settling_out.warning_message.is_none());

    // No readings when only known nodes were missed.
    let missed_only_ctx = Context {
        unreached_workers: vec!["box-2".into()],
        node_readers: BTreeMap::from([("0xbbb".into(), "box-2".into())]),
        known_nodes: BTreeSet::from(["0xbbb".into()]),
        ..Context::default()
    };
    let missed_only = parse(
        "mysterium",
        Input::new(
            json!({}),
            None,
            missed_only_ctx,
            vec![get_json(
                "/api/v2/node",
                200,
                json!({"nodes": [{"identity": "0xbbb", "nodeStatus": {"online": true}}]}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(missed_only.state, State::Error);
    assert_eq!(missed_only.error_kind, Some(ErrorKind::Unread));
    assert!(
        missed_only
            .error
            .contains("CashPilotClub tries again on the next collection.")
    );
}

#[test]
fn bytelixir_explanations_match_3x() {
    let make = |prev: Option<f64>, bal: &str| {
        parse(
            "bytelixir",
            Input::new(
                json!({}),
                None,
                Context {
                    previous_balance: prev,
                    ..Context::default()
                },
                vec![
                    get_text("/", 200, "<html>no balance</html>"),
                    get_json("/api/v1/user", 200, json!({"data": {"balance": bal}})),
                ],
            ),
        )
        .unwrap()
    };

    let zero = make(Some(1.0), "0");
    assert_eq!(zero.error_kind, Some(ErrorKind::Unread));
    assert!(zero.error.contains("CashPilotClub stored nothing"));
    assert!(zero.error.contains("withdrawable balance, $0.00."));

    let no_prev = make(None, "2.50");
    assert!(
        no_prev
            .error
            .contains("no earlier balance to check it against")
    );

    let lower = make(Some(5.0), "2.50");
    assert!(
        lower
            .error
            .contains("below the last recorded balance of $5.00")
    );

    let ok = make(Some(2.0), "2.50");
    assert_eq!(ok.state, State::Reading);
    assert_eq!(
        ok.warning_message.as_deref(),
        Some("Withdrawable balance only (HTML scrape failed, using API fallback)")
    );
}

#[test]
fn ocean_explanations_match_3x() {
    let bad_addr = parse(
        "ocean",
        Input::new(
            json!({"address": "not-a-btc-address"}),
            Some(1_800_000_000),
            Context::default(),
            vec![],
        ),
    )
    .unwrap();
    assert_eq!(bad_addr.error_kind, Some(ErrorKind::Auth));
    assert!(bad_addr.error.contains("without the .workername part"));

    let addr = "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";
    let warn_out = parse(
        "ocean",
        Input::new(
            json!({"address": addr}),
            Some(1_800_007_200),
            Context::default(),
            vec![get_json(
                &format!("/v1/statsnap/{addr}"),
                200,
                json!({
                    "result": {
                        "unpaid": "0",
                        "lastest_share_ts": 1_800_000_000,
                        "estimated_payout_next_block": "0.01",
                        "hashrate_300s": "500000"
                    }
                }),
            )],
        ),
    )
    .unwrap();
    assert_eq!(warn_out.state, State::Reading);
    assert!(warn_out.warning);
    let warn = warn_out.warning_message.as_deref().unwrap();
    assert!(warn.contains("OCEAN has had no shares from this address for 2 h."));
    assert!(warn.contains("CashPilotClub cannot count those payouts yet."));
}
