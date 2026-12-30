use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_payout_registry_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const REGISTRY: &str = "/api/payout-registry";
const BALANCES: &str = "/api/payout-balances";
const RECEIPTS: &str = "/api/payout-receipts";
const CONFIRM: &str = "/api/payout-registry/node/backup-confirm";

async fn request(
    app: &Router,
    f: &Value,
    role: Option<&str>,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(f.clone()));
    if let Some(role) = role {
        req = req.extension(Caller {
            uid: 7,
            role: role.into(),
        });
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn get(app: &Router, f: &Value, path: &str) -> Value {
    let (status, body) = request(app, f, Some("owner"), "GET", path, "").await;
    assert_eq!(status, 200, "{body}");
    body
}

#[tokio::test]
async fn owner_before_validation_on_every_operation() {
    let app = routes();
    for (method, path) in [
        ("GET", REGISTRY),
        ("GET", BALANCES),
        ("GET", RECEIPTS),
        ("POST", CONFIRM),
        ("DELETE", CONFIRM),
    ] {
        for (role, status, detail) in [
            (None, 401, "Not authenticated"),
            (Some("reader"), 403, "Read-only token"),
            (Some("fleet"), 403, "The fleet key only enrolls workers"),
            (Some("viewer"), 403, "Owner access required"),
            (Some("writer"), 403, "Owner access required"),
        ] {
            assert_eq!(
                request(&app, &Value::Null, role, method, path, "[").await,
                (status, json!({"detail":detail}))
            );
        }
    }
}

fn fleet() -> Value {
    json!({
        "now":"2026-01-01 00:00:00",
        "services":[{"slug":"node","docker":{"critical_volumes":[{},{"target":"/example"}]},
                        "payout":{"model":"minted","address_file":{},"chain":"bitcoin"}},
                    {"slug":"plain","payout":{"model":"internal"}}],
        "workers":[{"id":1,"name":"Beta","status":"online","containers":[
            {"slug":"node","status":"running","state_id":"old"},
            {"slug":"node","status":"stopped","state_id":"current"},{"slug":"node"}]},
            {"id":2,"name":"alpha","system_info":{"os":"Android"},"apps":[{"slug":"node","running":false}]},
            {"id":3,"containers":[{"slug":"node","status":"missing"}]}]
    })
}

#[tokio::test]
async fn manual_validation_preserves_error_precedence() {
    let app = routes();
    let f = fleet();
    let plain = "/api/payout-registry/plain/backup-confirm";
    for (path, body, status, detail) in [
        (plain, "malformed", 400, "Expected a JSON object."),
        (CONFIRM, "[]", 400, "Expected a JSON object."),
        (
            plain,
            "{}",
            404,
            "This service keeps no irreplaceable state to back up.",
        ),
        (CONFIRM, "{}", 400, "worker_id must be a number."),
        (
            CONFIRM,
            r#"{"worker_id":true}"#,
            400,
            "worker_id must be a number.",
        ),
        (
            CONFIRM,
            r#"{"worker_id":1.0}"#,
            400,
            "worker_id must be a number.",
        ),
        (
            CONFIRM,
            r#"{"worker_id":"1"}"#,
            400,
            "worker_id must be a number.",
        ),
        (
            CONFIRM,
            r#"{"worker_id":2}"#,
            404,
            "That box does not run this service.",
        ),
        (
            CONFIRM,
            r#"{"worker_id":3}"#,
            404,
            "That box does not run this service.",
        ),
    ] {
        assert_eq!(
            request(&app, &f, Some("owner"), "POST", path, body).await,
            (status, json!({"detail":detail}))
        );
    }
    for suffix in ["", "?worker_id=1.0", "?worker_id=1&worker_id=bad"] {
        assert_eq!(
            request(
                &app,
                &f,
                Some("owner"),
                "DELETE",
                &format!("{CONFIRM}{suffix}"),
                ""
            )
            .await,
            (400, json!({"detail":"worker_id must be a number."}))
        );
    }
    assert_eq!(
        request(
            &app,
            &f,
            Some("owner"),
            "DELETE",
            "/api/payout-registry/gone/backup-confirm?worker_id=-2",
            ""
        )
        .await,
        (200, json!({"ok":true}))
    );
}

#[tokio::test]
async fn backup_write_follows_fingerprint_age_and_delete_across_clones() {
    let app = routes();
    let mut f = fleet();
    f["confirmations"] = json!([{"slug":"node","worker_id":1,"confirmed_at":"2025-12-31 12:00:00","method":"prior"}]);
    let initial = get(&app, &f, REGISTRY).await;
    assert_eq!(
        initial["entries"][0]["backup"]["boxes"][0]["state"],
        "recheck"
    );
    assert_eq!(initial["summary"]["holding_irreplaceable_state"], 1);
    assert_eq!(
        initial["entries"][0]["runs_on"],
        json!([
            {"name":"alpha","status":"stopped","online":false},
            {"name":"Beta","status":"running","online":true}
        ])
    );
    assert_eq!(
        request(
            &app,
            &f,
            Some("owner"),
            "POST",
            CONFIRM,
            r#"{"worker_id":1}"#
        )
        .await,
        (200, json!({"ok":true}))
    );
    f["now"] = json!("2026-07-03 00:00:00");
    let checked = get(&app, &f, REGISTRY).await;
    assert_eq!(checked["summary"]["holding_irreplaceable_state"], 0);
    assert_eq!(
        checked["entries"][0]["backup"],
        json!({"confirmed":true,"boxes":[
        {"worker_id":1,"name":"Beta","online":true,"tracks_changes":true,
        "method":"manual","confirmed_at":"2026-01-01 00:00:00","state":"confirmed"}]})
    );
    f["now"] = json!("2026-07-03 00:00:01");
    assert_eq!(
        get(&app, &f, REGISTRY).await["entries"][0]["backup"]["boxes"][0]["state"],
        "expired"
    );
    f["workers"][0]["containers"][1]["state_id"] = json!("different");
    assert_eq!(
        get(&app, &f, REGISTRY).await["entries"][0]["backup"]["boxes"][0]["state"],
        "changed"
    );
    let path = format!("{CONFIRM}?worker_id=7&worker_id=%20%2B1%20");
    for _ in 0..2 {
        assert_eq!(
            request(&app, &f, Some("owner"), "DELETE", &path, "").await,
            (200, json!({"ok":true}))
        );
        assert_eq!(
            get(&app, &f, REGISTRY).await["entries"][0]["backup"]["boxes"][0]["state"],
            "none"
        );
    }
    assert_eq!(
        get(&routes(), &f, REGISTRY).await["entries"][0]["backup"]["boxes"][0]["state"],
        "recheck"
    );
}

#[tokio::test]
async fn placement_and_distinct_missing_unreadable_and_tracked_rows() {
    let app = routes();
    let mut f = json!({
        "services":[{"slug":"absent","payout":{"model":"new-kind"}},
            {"slug":"tracked","payout":{"model":"external","address_source":"collector"}},
            {"slug":"Old","payout":{"model":"internal"}},
            {"slug":"env","payout":{"model":"external","address_env":"DEST"}}],
        "deployments":[{"slug":"tracked","status":"external"},{"slug":"Old"},{"slug":"env","address":" fleet "}],
        "workers":[{"id":1,"name":"Z","containers":[{"slug":"env"}],"records":{"env":null}},
            {"id":2,"name":"B","containers":[{"slug":"env"}],"records":{"env":" known "}},
            {"id":3,"name":"A","system_info":{"proxied":[{"slug":"env","routed":true}]}}],
        "config":null
    });
    let registry = get(&app, &f, REGISTRY).await;
    let entries = registry["entries"].as_array().unwrap();
    let order: Vec<_> = entries
        .iter()
        .map(|e| e["slug"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["env", "Old", "tracked", "absent"]);
    assert_eq!(entries[0]["address"], "known");
    assert_eq!(entries[0]["address_missing_on"], json!(["Z"]));
    assert_eq!(entries[0]["address_unchecked"], "record");
    assert_eq!(entries[2]["address_unchecked"], "settings");
    assert_eq!(entries[2]["address_missing"], false);
    assert_eq!(entries[3]["model"], "unknown");
    assert_eq!(
        registry["summary"],
        json!({"total":4,"deployed":1,"needs_an_address":1,
        "recorded_not_running":1,"unclassified":1,"holding_irreplaceable_state":0})
    );
    f["workers"] = Value::Null;
    let fallback = get(&app, &f, REGISTRY).await;
    assert_eq!(fallback["summary"]["deployed"], 2);
    assert_eq!(fallback["entries"][0]["address"], "fleet");
    assert_eq!(fallback["entries"][0]["runs_on_unknown"], true);
    assert_eq!(fallback["entries"][2]["deployed"], false);
}

/// A Mysterium node without a payout address answers with the all-zero one.
#[tokio::test]
async fn the_all_zero_address_is_no_address() {
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const REAL: &str = "0x00000000000000000000000000000000000000a1";
    let app = routes();
    let mut f = json!({
        "services":[{"slug":"node","payout":{"model":"external","chain":"polygon",
                "address_source":"manual","address_read":{}}},
            {"slug":"env","payout":{"model":"external","address_env":"DEST"}}],
        "workers":[
            {"id":1,"name":"A","status":"online","reads":[{"slug":"node","address":ZERO}],
             "records":{"env":ZERO},
             "containers":[{"slug":"node","status":"running"},{"slug":"env","status":"running"}]},
            {"id":2,"name":"B","status":"online","reads":[{"slug":"node","address":ZERO}],
             "containers":[{"slug":"node","status":"running"}]}]
    });
    let registry = get(&app, &f, REGISTRY).await;
    assert_eq!(registry["summary"]["needs_an_address"], 2);
    for row in registry["entries"].as_array().unwrap() {
        assert_eq!(row["address"], Value::Null, "{row}");
        assert_eq!(row["addresses"], json!([]), "{row}");
        assert_eq!(row["address_missing"], true, "{row}");
        assert_eq!(row["address_unchecked"], Value::Null, "{row}");
    }
    assert_eq!(get(&app, &f, BALANCES).await["checked"], 0);

    // One node has an address. The row names the other one.
    f["workers"][1]["reads"][0]["address"] = json!(REAL);
    let registry = get(&app, &f, REGISTRY).await;
    let node = &registry["entries"][1];
    assert_eq!(node["address"], REAL);
    assert_eq!(node["address_missing"], true);
    assert_eq!(node["address_missing_on"], json!(["A"]));

    // One node without an address and one that did not answer: the row says both.
    let mut mixed = f.clone();
    mixed["workers"][1]["reads"] = json!([]);
    let registry = get(&app, &mixed, REGISTRY).await;
    let node = &registry["entries"][1];
    assert_eq!(node["address_missing"], true);
    assert_eq!(node["address_unchecked"], "outside");

    // A node that did not answer stays "not checked".
    f["workers"][0]["reads"] = json!([]);
    let registry = get(&app, &f, REGISTRY).await;
    let node = &registry["entries"][1];
    assert_eq!(node["address_missing"], false);
    assert_eq!(node["address_unchecked"], "outside");
}

#[tokio::test]
async fn minted_reads_are_deduplicated_and_ambiguous_rows_are_skipped() {
    let app = routes();
    let mut f = fleet();
    f["workers"][0]["reads"] = json!([
        {"slug":"node","address":"y"},{"slug":"node","address":"x"},
        {"slug":"node","address":"x"},{"slug":"node","address":"ignore","error":true}
    ]);
    let registry = get(&app, &f, REGISTRY).await;
    let node = &registry["entries"][0];
    assert_eq!(
        node["addresses"],
        json!([{"address":"x","servers":["Beta"]},{"address":"y","servers":["Beta"]}])
    );
    assert!(node["address"].is_null());
    assert_eq!(
        get(&app, &f, BALANCES).await,
        json!({"balances":{},"checked":0,"unreadable":0})
    );
    assert_eq!(
        get(&app, &f, RECEIPTS).await,
        json!({"receipts":{},"findings":{}})
    );
    f["workers"][0]["reads"][0]["address"] = json!("x");
    assert_eq!(
        get(&app, &f, BALANCES).await["balances"]["node"]["state"],
        "unreachable"
    );
    f["workers"][0]["status"] = json!("offline");
    assert_eq!(
        get(&app, &f, REGISTRY).await["entries"][0]["addresses"],
        json!([])
    );
}

fn destinations() -> Value {
    let mut f = json!({"now":"2026-01-08 00:00:00","services":[],"config":{},"observations":[]});
    for (slug, chain, amount) in [
        ("pool", "bitcoin", "0.123456789012345678"),
        ("private", "monero", "4"),
        ("bad", "ethereum", "1"),
        ("off", "polygon", "6"),
        ("ignored", "other", "8"),
        ("limited", "kaspa", "0"),
    ] {
        f["services"]
            .as_array_mut()
            .unwrap()
            .push(json!({"slug":slug,
            "payout":{"model":"external","chain":chain,"address_source":"collector"}}));
        let address = format!("BC1-{slug}");
        f["config"][format!("{slug}_address")] = json!(address);
        f["observations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"chain":chain,"address":address,
            "balance":{"amount":amount,"pending":"-0.00000001","source":"fixture"}}));
    }
    f["observations"][2]["balance"]["state"] = json!("invalid");
    f["observations"][3]["balance"]["state"] = json!("unsupported");
    f
}

#[tokio::test]
async fn precision_private_chains_and_unsupported_receipt_reasons() {
    let app = routes();
    let mut f = destinations();
    let body = get(&app, &f, BALANCES).await;
    assert_eq!(body["checked"], 4);
    assert_eq!(body["unreadable"], 1);
    let b = &body["balances"];
    assert_eq!(
        b["pool"],
        json!({"state":"known","chain":"bitcoin","symbol":"BTC","private":false,
        "amount":"0.123456789012345678","pending":"-0.00000001","source":"fixture","detail":null})
    );
    assert_eq!(b["private"]["private"], true);
    assert!(b["private"]["amount"].is_null() && b["bad"]["pending"].is_null());
    assert!(b.get("ignored").is_none());
    let r = get(&app, &f, RECEIPTS).await;
    assert_eq!(r["receipts"]["private"]["reason"], "monero");
    assert_eq!(r["receipts"]["ignored"]["reason"], "no_explorer");
    assert_eq!(r["receipts"]["limited"]["reason"], "kaspa_history");
    assert_eq!(r["receipts"]["bad"]["state"], "no_key");
    assert!(r["receipts"]["pool"]["arrived"].is_null());
    f["observations"][5]["balance"]["amount"] = json!("0.1");
    assert_eq!(
        get(&app, &f, RECEIPTS).await["receipts"]["limited"]["arrived"],
        true
    );
}

fn overdue() -> Value {
    let mut f = destinations();
    f["services"][0]["cashout"] =
        json!({"method":"auto","min_fixed":true,"min_amount":1,"currency":" btc "});
    f["observations"][0]["receipt"] = json!({"arrived":false,"source":"initial"});
    f["observations"][0]["fresh_receipt"] = json!({"arrived":false,"source":"refresh"});
    f["history"]["pool"]=Value::Array((1..=8).map(|day|json!({
        "date":format!("2026-01-{day:02}"),"payout_address":"bc1-pool","daily_low":day+1,"balance":day+2,"currency":"BTC"
    })).collect());
    f
}

#[tokio::test]
async fn warning_requires_fresh_negative_and_unchanged_history() {
    let app = routes();
    let mut f = overdue();
    let r = get(&app, &f, RECEIPTS).await;
    assert_eq!(
        r["findings"],
        json!({"pool":{"held_days":7,"minimum":"1","currency":"BTC","address":"BC1-pool"}})
    );
    assert_eq!(r["receipts"]["pool"]["source"], "refresh");
    f["fresh_history"]["pool"] = json!([]);
    let changed = get(&app, &f, RECEIPTS).await;
    assert_eq!(changed["findings"], json!({}));
    assert_eq!(changed["receipts"]["pool"]["source"], "refresh");
    f["fresh_history"] = Value::Null;
    f["observations"][0]["fresh_receipt"]["arrived"] = json!(true);
    let paid = get(&app, &f, RECEIPTS).await;
    assert_eq!(paid["receipts"]["pool"]["arrived"], true);
    assert_eq!(paid["findings"], json!({}));
    f["observations"][0]["fresh_receipt"] = Value::Null;
    let failed = get(&app, &f, RECEIPTS).await;
    assert_eq!(failed["receipts"]["pool"]["source"], "initial");
    assert_eq!(failed["findings"], json!({}));
}

#[tokio::test]
async fn fresh_history_compares_readings_by_value() {
    let app = routes();
    let mut f = overdue();
    let mut fresh = f["history"]["pool"].clone();
    fresh[0]["daily_low"] = json!(2.0);
    fresh[0]["balance"] = json!(3.0);
    f["fresh_history"]["pool"] = fresh.clone();
    let same = get(&app, &f, RECEIPTS).await;
    assert_eq!(same["findings"]["pool"]["held_days"], 7);
    fresh[0]["daily_low"] = json!(2.5);
    f["fresh_history"]["pool"] = fresh;
    assert_eq!(get(&app, &f, RECEIPTS).await["findings"], json!({}));
}

#[tokio::test]
async fn uncertain_evidence_suppresses_warning_and_refresh() {
    let app = routes();
    for (path, value) in [
        ("/history/pool/3/currency", json!("USD")),
        ("/history/pool/4/date", json!("2026-01-04")),
        ("/history/pool/6/payout_address", json!("other")),
        ("/history/pool/3/daily_low", Value::Null),
        ("/history/pool/3/balance", json!(99)),
        ("/history/pool/0/daily_low", json!(1)),
        ("/now", json!("2026-01-10 12:00:00")),
        ("/services/0/cashout/min_fixed", json!(false)),
        ("/services/0/cashout/method", json!("manual")),
        ("/observations/0/receipt/arrived", json!(true)),
    ] {
        let mut f = overdue();
        *f.pointer_mut(path).unwrap() = value;
        let r = get(&app, &f, RECEIPTS).await;
        assert_eq!(r["findings"], json!({}), "{path}");
        assert_eq!(r["receipts"]["pool"]["source"], "initial", "{path}");
    }
}
