use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_fleet_summary_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn economics(fixture: Value) -> Value {
    let req = Request::get("/api/fleet/economics")
        .extension(Caller {
            uid: 1,
            role: "owner".to_owned(),
        })
        .extension(Fixture(fixture))
        .body(Body::empty())
        .unwrap();
    let resp = routes().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn gross_splits_by_copy_and_net_only_compares_matching_rows() {
    let result = economics(
        json!({"config":{"power_currency":"USD","electricity_price_per_kwh":"0.20",
        "worker_box_watts":"100","worker_1_watts":"25","worker_2_rent":"4","worker_3_watts":"20"},
        "workers":[
            {"id":1,"client_id":"box","name":"first","status":"online","containers":[{"slug":"s"}],
             "system_info":{"proxied":[{"routed":true,"slug":"s"},{"slug":"s"}]}},
            {"id":2,"status":"online","system_info":{"os":"Android"},"apps":[{"slug":"s"}]},
            {"id":3,"status":"offline","containers":[{"slug":"s"}]}
        ],"earned":{"s":30}}),
    )
    .await;
    let rows = &result["machines"];
    assert_eq!(rows[0]["monthly_gross"], 20.0);
    assert_eq!(rows[1]["monthly_gross"], 10.0);
    assert_eq!(rows[1]["electricity_unknown"], true);
    assert_eq!(rows[1]["monthly_cost"], 4.0);
    assert!(rows[2]["monthly_gross"].is_null());
    assert_eq!(result["monthly_gross"], 30.0);
    assert_eq!(result["monthly_cost"], 14.6);
    assert_eq!(result["monthly_net"], 5.4);
    assert_eq!(result["cost_unknown_for"], 2);
    assert_eq!(result["gross_unknown_for"], 1);
    assert!(result["monthly_rent"].is_null());
    assert!(result["summary_i18n"].is_null());
}

#[tokio::test]
async fn unread_rental_and_incomplete_inventory_do_not_gain_break_even_tariffs() {
    let result = economics(json!({"config":{"power_currency":"USD","worker_1_rent":"8","worker_1_unmetered":"true",
        "worker_2_watts":"25","worker_3_watts":"25","worker_4_rent":"5","worker_4_rent_currency":"EUR"},
        "workers":[
            {"id":1,"status":"online","containers":[{"slug":"unread"}]},
            {"id":2,"status":"online","system_info":{"docker_available":true,"routes_read":false}},
            {"id":3,"status":"online","system_info":{"docker_available":true}},
            {"id":4,"status":"online","containers":[{"slug":"read"}]}
        ],"earned":{"read":3,"unread":0},"measured":["read"]})).await;
    let rows = &result["machines"];
    assert_eq!(rows[0]["gross_unread"], true);
    assert_eq!(rows[0]["summary_i18n"]["money"], json!(["rent"]));
    assert!(rows[1]["break_even_tariff"].is_null());
    assert_eq!(
        rows[2]["break_even_tariff"],
        json!({"currency":"USD","price_per_kwh":0.0})
    );
    assert!(rows[3]["monthly_cost"].is_null());
    assert_eq!(result["monthly_rent"], 8.0);
    assert_eq!(result["cost_known_for"], 1);
    assert!(result["monthly_net"].is_null());
    assert_eq!(result["losing_money"], json!([]));
}

#[tokio::test]
async fn missing_rates_keep_usd_break_even_and_typed_tariff_separate() {
    let result = economics(
        json!({"config":{"power_price_per_kwh":"0.25","worker_1_watts":"18"},
        "workers":[{"id":1,"status":"online","containers":[{"slug":"a"}]}],"earned":{"a":0.99}}),
    )
    .await;
    assert_eq!(result["fx_unavailable"], true);
    assert_eq!(result["currency"], "USD");
    assert_eq!(result["tariff_currency"], "EUR");
    assert_eq!(result["tariff_price_per_kwh"], 0.25);
    assert_eq!(
        result["machines"][0]["break_even_tariff"],
        json!({"currency":"USD","price_per_kwh":0.0753})
    );
    assert!(result["monthly_cost"].is_null());
    assert!(result["monthly_heat_credit"].is_null());
    assert!(result["monthly_net"].is_null());
}

#[tokio::test]
async fn heating_uses_trailing_calendar_days_and_miners_stay_outside_totals() {
    let result = economics(json!({"today":"2026-01-15","now":500,"rates_usd":{"EUR":2.0},
        "config":{"power_price_per_kwh":"0.10","worker_1_watts":"100","worker_1_heat":"Resistive","worker_1_heat_months":"01,1"},
        "workers":[{"id":1,"status":"online","containers":[{"slug":"a"}],"system_info":{"miners":{"devices":[
            {"target":"axeos://192.168.1.5","protocol":"axeos","watts":50,"read_at":"1970-01-01T00:05:20Z","ok":true},
            {"target":"axeos://192.168.1.5","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"axeos://192.168.1.6","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:05:19Z","ok":true},
            {"target":"axeos://192.168.1.7","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:21Z","ok":true},
            {"target":"axeos://192.168.1.11","protocol":"axeos","watts":40,"read_at":500,"ok":true},
            {"target":"miner-1","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"axeos://8.8.8.8","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"axeos://[::ffff:8.8.8.8]","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"axeos://[fd00:ec2::254]","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"axeos://user:pass@192.168.1.8","protocol":"axeos","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"http://192.168.1.9","protocol":"http","watts":40,"read_at":"1970-01-01T00:08:20Z","ok":true},
            {"target":"cgminer://10.0.0.12:4028","protocol":"cgminer","watts":1200,"read_at":"1970-01-01T00:08:10Z","ok":true}
        ]}}}],"earned":{"a":10}})).await;
    assert_eq!(result["monthly_cost"], 14.6);
    assert_eq!(result["monthly_heat_credit"], 7.3);
    assert_eq!(result["monthly_net"], 2.7);
    assert_eq!(result["lan_miners_monthly_cost"], 182.5);
    let miners = result["lan_miners"].as_array().unwrap();
    assert_eq!(miners.len(), 2);
    assert_eq!(miners[0]["target"], "axeos://192.168.1.5");
    assert_eq!(miners[1]["target"], "cgminer://10.0.0.12:4028");
    assert!(!result.to_string().contains("user:pass"));
    assert_eq!(result["machines"][0]["heat_settings"]["heat_months"], "1");
    assert_eq!(result["machines"][0]["heat_covers_all_in_season"], true);
    assert_eq!(
        result["summary_i18n"]["money"],
        json!(["cost", "gross", "heat", "rent"])
    );
    assert!(result["summary"].as_str().unwrap().contains("7.30"));
}

#[tokio::test]
async fn external_devices_keep_unpriced_estimates_distinct_from_credited_days() {
    let result = economics(json!({"config":{"power_currency":"USD","power_price_per_kwh":"0.2","power_device_pool_watts":10},
        "services":[{"slug":"pool","name":"Pool","category":"mining","payment":{"currency":"BTC"},"collector":{"accrual":"pool"}},
            {"slug":"rig","requirements":{"gpu":true}},{"slug":"other"}],
        "deployments":[{"slug":"pool","status":"external"},{"slug":"pool","status":"external"},
            {"slug":"other","status":"external"},{"slug":"rig","status":"external"}],
        "earned":{"pool":8},"covered_days":{"pool":3},"pool_hashrate":{"pool":{"hashrate_hs":4294967296_u64,"measured_at":100}},
        "network_stats":{"state":"known","source":"synthetic","difficulty":86400,"reward_btc_per_block":1}})).await;
    let rows = &result["machines"];
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["gross_basis"], "accrued");
    assert_eq!(rows[0]["expected"]["monthly_coin"], 30.0);
    assert_eq!(rows[0]["expected"]["credited_days_coin"], 3.0);
    assert!(rows[0]["expected"]["monthly_usd"].is_null());
    assert!(rows[1]["monthly_gross"].is_null());
    assert_eq!(result["gross_unknown_for"], 1);
    assert_eq!(result["monthly_net"], 6.54);
    assert!(result["lan_miners_monthly_cost"].is_null());
}

#[tokio::test]
async fn overflowing_fuel_heat_price_is_not_activated() {
    let result = economics(json!({
        "today": "2026-12-15",
        "rates_usd": {"EUR": 2.0},
        "config": {
            "power_currency": "EUR",
            "power_price_per_kwh": "0.10",
            "worker_1_watts": "100",
            "worker_1_heat": "fuel",
            "worker_1_heat_price": "1e308",
            "worker_1_heat_months": "12"
        },
        "workers": [{"id": 1, "name": "box", "status": "online", "containers": [{"slug": "a"}]}],
        "earned": {"a": 10}
    }))
    .await;
    let row = &result["machines"][0];
    assert!(row.get("heat").is_none());
    assert!(row.get("heat_credit").is_none());
    assert!(row.get("heat_covers_all_in_season").is_none());
}

#[tokio::test]
async fn overflowing_rent_conversion_matches_oracle_without_losing_money() {
    let result = economics(json!({
        "rates_usd": {"EUR": 2.0},
        "config": {
            "power_currency": "EUR",
            "worker_1_unmetered": "true",
            "worker_1_rent": "1e308",
            "worker_1_rent_currency": "EUR"
        },
        "workers": [{"id": 1, "name": "box", "status": "online", "containers": [{"slug": "a"}]}],
        "earned": {"a": 10},
        "measured": ["a"]
    }))
    .await;
    let row = &result["machines"][0];
    assert_eq!(row["verdict"], "not_metered");
    assert!(row["monthly_cost"].is_null());
    assert!(row["monthly_net"].is_null());
    assert_eq!(result["losing_money"], json!([]));
    assert_eq!(result["cost_unknown_for"], 0);
}

#[tokio::test]
async fn currency_symbols_and_missing_rate_vs_missing_draw_match_3x() {
    // Saved "€" normalizes to EUR and uses the EUR exchange rate.
    let priced = economics(json!({
        "rates_usd": {"EUR": 2.0},
        "config": {"power_currency": "€", "power_price_per_kwh": "0.10", "worker_1_watts": "100"},
        "workers": [{"id": 1, "name": "box", "status": "online", "containers": [{"slug": "a"}]}],
        "earned": {"a": 10},
        "measured": ["a"]
    }))
    .await;
    assert_eq!(priced["tariff_currency"], "EUR");
    assert_eq!(priced["machines"][0]["monthly_cost"], 14.6);
    assert_eq!(
        priced["machines"][0]["summary_i18n"]["key"],
        "machine_economics.losing_money"
    );

    // Saved price with no rate names the missing rate when draw is known,
    // and still names power_draw first when draw is absent.
    let unpriced = economics(json!({
        "config": {
            "power_currency": "£",
            "power_price_per_kwh": "0.20",
            "worker_1_watts": "20",
            "worker_3_watts": "20",
            "worker_3_rent": "5",
            "worker_3_rent_currency": "USD"
        },
        "workers": [
            {"id": 1, "name": "with-draw", "status": "online", "containers": [{"slug": "a"}]},
            {"id": 2, "name": "no-draw", "status": "online", "containers": [{"slug": "a"}]},
            {"id": 3, "name": "vps", "status": "online", "containers": [{"slug": "a"}]}
        ],
        "earned": {"a": 9},
        "measured": ["a"]
    }))
    .await;
    assert_eq!(unpriced["tariff_currency"], "GBP");
    assert_eq!(unpriced["fx_unavailable"], true);
    assert_eq!(
        unpriced["machines"][0]["summary_i18n"]["params"]["missing"],
        "rate"
    );
    assert!(
        unpriced["machines"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("an exchange rate for your tariff currency")
    );
    assert_eq!(
        unpriced["machines"][1]["summary_i18n"]["params"]["missing"],
        "power_draw"
    );
    assert!(
        unpriced["machines"][1]["summary"]
            .as_str()
            .unwrap()
            .contains("this machine's power draw")
    );
    assert_eq!(
        unpriced["machines"][2]["summary_i18n"]["params"]["missing"],
        "rate"
    );
    assert!(
        unpriced["machines"][2]["summary"]
            .as_str()
            .unwrap()
            .contains("an exchange rate for your tariff currency")
    );
}

#[tokio::test]
async fn btc_tariff_break_even_answers_in_usd() {
    let result = economics(json!({
        "rates_usd": {"BTC": 60000.0},
        "config": {
            "power_currency": "BTC",
            "power_price_per_kwh": "0.000003",
            "worker_1_watts": "100"
        },
        "workers": [
            {"id": 1, "name": "rig", "status": "online", "containers": [{"slug": "a"}]}
        ],
        "earned": {"a": 51.67}
    }))
    .await;
    assert_eq!(result["tariff_currency"], "BTC");
    assert_eq!(
        result["machines"][0]["break_even_tariff"],
        json!({"currency": "USD", "price_per_kwh": 0.7078})
    );
}

#[tokio::test]
async fn expanded_iso4217_fiat_tariff_break_even_answers_in_local_currency() {
    let result = economics(json!({
        "rates_usd": {"KWD": 3.25},
        "config": {
            "power_currency": "KWD",
            "power_price_per_kwh": "0.050",
            "worker_1_watts": "100"
        },
        "workers": [
            {"id": 1, "name": "rig", "status": "online", "containers": [{"slug": "a"}]}
        ],
        "earned": {"a": 51.67}
    }))
    .await;
    assert_eq!(result["tariff_currency"], "KWD");
    assert_eq!(
        result["machines"][0]["break_even_tariff"]["currency"],
        "KWD"
    );

    let metal = economics(json!({
        "rates_usd": {"XAU": 2500.0},
        "config": {
            "power_currency": "XAU",
            "power_price_per_kwh": "0.0001",
            "worker_1_watts": "100"
        },
        "workers": [
            {"id": 1, "name": "rig", "status": "online", "containers": [{"slug": "a"}]}
        ],
        "earned": {"a": 51.67}
    }))
    .await;
    assert_eq!(metal["machines"][0]["break_even_tariff"]["currency"], "USD");
}
