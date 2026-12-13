use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_activity_api::{Caller, Fixture, RefreshIntent, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const SUMMARY: &str = "/api/activity/summary";
const DETAIL: &str = "/api/activity/container?worker_id=2&container=demo";
const SETTINGS: &str = "/api/activity/settings";
const DELETE: &str = "/api/activity/delete";
const REFRESH: &str = "/api/activity/asn/refresh";

async fn request(
    app: &Router,
    fixture: &Value,
    role: Option<&str>,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value, Option<RefreshIntent>) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(fixture.clone()));
    if let Some(role) = role {
        req = req.extension(Caller {
            uid: 0,
            role: role.into(),
        });
    }
    let req = req
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let intent = response.extensions().get::<RefreshIntent>().copied();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value, intent)
}

async fn owner(app: &Router, fixture: &Value, path: &str, body: Value) -> Value {
    let method = if body.is_null() { "GET" } else { "POST" };
    let (status, value, _) = request(app, fixture, Some("owner"), method, path, body).await;
    assert_eq!(status, 200, "{value}");
    value
}

fn fixture() -> Value {
    json!({
        "now":172800,
        "workers":[
            {"id":1,"name":"Zulu","system_info":"malformed"},
            {"id":2,"name":"alpha","client_id":"west","status":"up","system_info":"{\"features\":[\"activity\"]}"},
            {"id":3,"name":"phone","system_info":{"os":" Android "}},
            {"id":4,"system_info":{"device_type":"android"}}
        ],
        "config":{"worker_west_activity":" YES ", "worker_2_activity":"false", "worker_1_activity":"1"},
        "last_status":{"2":{"worker_status":"ok","window_end":169500}},
        "activity_samples":[
            {"worker_id":2,"container":"demo","window_end":169500,"status":"ok","members":"[\"demo\"]","listen_ports":"broken","truncated":1},
            {"worker_id":2,"container":"demo","window_end":165900,"opens":2,"attempt_fails":1,"est_max":4},
            {"worker_id":2,"container":"demo","window_end":169200,"opens":3,"est_max":2},
            {"worker_id":1,"container":"previous","window_end":70000}
        ],
        "activity_hourly":[
            {"worker_id":2,"container":"demo","hour":165600,"dim":"port","value":"tcp/443","sightings":3},
            {"worker_id":2,"container":"demo","hour":169200,"dim":"port","value":"tcp/443","sightings":1},
            {"worker_id":2,"container":"demo","hour":169200,"dim":"port","value":"tcp/80","sightings":4},
            {"worker_id":2,"container":"demo","hour":169200,"dim":"class","value":"public","sightings":9},
            {"worker_id":2,"container":"demo","hour":169200,"dim":"oclass","value":"public","sightings":7}
        ],
        "activity_dest_raw":[
            {"worker_id":2,"container":"demo","window_end":86399,"ip":"192.0.2.1","dir":"out","proto":"tcp","port":80,"class":"public"},
            {"worker_id":2,"container":"demo","window_end":86400,"ip":"192.0.2.2","dir":"out","proto":"tcp","port":80,"class":"public"},
            {"worker_id":2,"container":"demo","window_end":86400,"ip":"192.0.2.3","dir":"out","proto":"tcp","port":443,"class":"public","seen":4}
        ],
        "alerts":[
            {"kind":"activity_example","subject":"west:demo:public","created_at":"1970-01-02 00:00:00"},
            {"kind":"activity_example","subject":"west:demo","created_at":"1970-01-01 23:59:59"},
            {"kind":"other","subject":"west:demo","created_at":"1970-01-03 00:00:00"}
        ]
    })
}

#[tokio::test]
async fn every_route_requires_owner_and_rejects_other_methods() {
    let app = routes();
    let f = json!({"role":"owner"});
    for (method, path) in [
        ("GET", "/api/audit"),
        ("GET", SUMMARY),
        ("GET", DETAIL),
        ("POST", SETTINGS),
        ("POST", DELETE),
        ("POST", REFRESH),
    ] {
        for (role, expected, detail) in [
            (None, 401, "Not authenticated"),
            (Some("reader"), 403, "Read-only token"),
            (Some("fleet"), 403, "The fleet key only enrolls workers"),
            (Some("viewer"), 403, "Owner access required"),
            (Some("writer"), 403, "Owner access required"),
        ] {
            let (status, value, intent) = request(
                &app,
                &f,
                role,
                method,
                path,
                json!({"worker_id":2,"enabled":true}),
            )
            .await;
            assert_eq!(
                (status, value, intent),
                (expected, json!({"detail":detail}), None)
            );
        }
        let wrong = if method == "GET" { "HEAD" } else { "GET" };
        assert_eq!(
            request(&app, &f, Some("owner"), wrong, path, Value::Null)
                .await
                .0,
            405
        );
    }
}

#[tokio::test]
async fn audit_projects_only_columns_and_clamps_limit_after_ordering() {
    let app = routes();
    let events: Vec<_> = (1..=1005)
        .map(|id| json!({"id":id,"action":"demo","extra":"omit"}))
        .collect();
    let f = json!({"audit_events":events});
    for (query, size) in [
        ("", 100),
        ("?limit=0", 1),
        ("?limit=2000", 1000),
        ("?limit=10&limit=2", 2),
    ] {
        let rows = owner(&app, &f, &format!("/api/audit{query}"), Value::Null).await;
        assert_eq!(rows.as_array().unwrap().len(), size);
        assert_eq!(
            rows[0],
            json!({"id":1005,"created_at":"","action":"demo","target":"","outcome":"","actor":null,"actor_uid":null,"worker_id":null,"detail":""})
        );
        assert_eq!(rows[size - 1]["id"], 1006 - size);
    }
}

#[tokio::test]
async fn summary_filters_phones_projects_latest_and_counts_only_recent_activity() {
    let value = owner(&routes(), &fixture(), SUMMARY, Value::Null).await;
    assert_eq!(value["days"], 1);
    assert_eq!(value["workers"].as_array().unwrap().len(), 2);
    let worker = &value["workers"][0];
    assert_eq!(worker["worker_id"], 2);
    assert_eq!(worker["enabled"], true);
    assert_eq!(worker["supported"], true);
    assert_eq!(worker["round"]["window_end"], 169500);
    let row = &worker["containers"][0];
    assert_eq!(row["members"], json!(["demo"]));
    assert_eq!(row["listen_ports"], json!([]));
    assert_eq!(row["truncated"], true);
    assert_eq!(
        row["series"],
        json!([
            [165900, 2, 1, 4],
            [169200, 3, null, 2],
            [169500, null, null, null]
        ])
    );
    assert_eq!(row["top_ports"], json!([["tcp/443", 4], ["tcp/80", 4]]));
    assert_eq!(row["classes"], json!({"public":7}));
    assert_eq!(row["alerts"], 1);
    assert_eq!(value["workers"][1]["enabled"], true);
    assert_eq!(value["workers"][1]["last_window"], 70000);
    assert_eq!(value["workers"][1]["containers"], json!([]));
    assert!(!value.to_string().contains("192.0.2."));
}

#[tokio::test]
async fn detail_groups_by_ending_hour_with_nulls_and_separate_raw_cutoff() {
    let value = owner(
        &routes(),
        &fixture(),
        &format!("{DETAIL}&days=7"),
        Value::Null,
    )
    .await;
    assert_eq!(
        value["series"],
        json!([[165600, 5, 1, 4], [169200, null, null, null]])
    );
    assert_eq!(value["dims"]["class"], json!([["public", 9]]));
    assert_eq!(value["raw_hours"], 24);
    assert_eq!(value["raw"].as_array().unwrap().len(), 2);
    assert_eq!(
        value["raw"][0],
        json!({"window_end":86400,"ip":"192.0.2.3","dir":"out","proto":"tcp","port":443,"class":"public","asn":"","cc":"","seen":4})
    );
    let empty = owner(
        &routes(),
        &fixture(),
        "/api/activity/container?worker_id=2&container=new+name&days=30",
        Value::Null,
    )
    .await;
    assert_eq!(
        empty,
        json!({"worker_id":2,"name":"alpha","container":"new name","days":30,"series":[],"dims":{},"raw":[],"raw_hours":24})
    );
}

#[tokio::test]
async fn cloned_router_preserves_edits_and_fresh_router_starts_clean() {
    let app = routes();
    let f = fixture();
    let off = owner(&app, &f, SETTINGS, json!({"worker_id":"2","enabled":"off"})).await;
    assert_eq!(off, json!({"worker_id":2,"enabled":false,"deleted_raw":3}));
    let summary = owner(&app, &f, SUMMARY, Value::Null).await;
    assert_eq!(summary["workers"][0]["enabled"], false);
    assert!(summary["workers"][0]["round"].is_null());
    assert_eq!(
        summary["workers"][0]["containers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    owner(&app, &f, SETTINGS, json!({"worker_id":2,"enabled":true})).await;
    assert_eq!(owner(&app, &f, DETAIL, Value::Null).await["raw"], json!([]));
    for count in [8, 0] {
        assert_eq!(
            owner(&app, &f, DELETE, json!({"worker_id":2})).await,
            json!({"worker_id":2,"deleted":count})
        );
    }
    let after = owner(&app, &f, SUMMARY, Value::Null).await;
    assert_eq!(after["workers"][0]["enabled"], true);
    assert_eq!(after["workers"][0]["containers"], json!([]));
    assert!(after["workers"][0]["last_window"].is_null());
    assert_eq!(after["workers"][1]["last_window"], 70000);
    assert_eq!(
        owner(&routes(), &f, DETAIL, Value::Null).await["raw"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn failed_raw_delete_leaves_switch_off_and_reports_null() {
    let app = routes();
    let mut f = fixture();
    f["raw_delete_failed"] = json!(true);
    assert_eq!(
        owner(&app, &f, SETTINGS, json!({"worker_id":2,"enabled":false})).await,
        json!({"worker_id":2,"enabled":false,"deleted_raw":null})
    );
    assert_eq!(
        owner(&app, &f, SUMMARY, Value::Null).await["workers"][0]["enabled"],
        false
    );
    assert_eq!(
        owner(&app, &f, DELETE, json!({"worker_id":2})).await["deleted"],
        11
    );
}

#[tokio::test]
async fn refresh_is_a_response_intent_only_and_uses_fixed_error_details() {
    let app = routes();
    for (fixture, status, expected, attempted) in [
        (
            json!({"asn":{"download_enabled":false},"refresh":"busy"}),
            409,
            json!({"detail":"The download is disabled (CASHPILOT_ACTIVITY_ASN_URL is empty)."}),
            false,
        ),
        (
            json!({"refresh":"busy"}),
            409,
            json!({"detail":"A download is already running."}),
            true,
        ),
        (
            json!({"refresh":"failed"}),
            502,
            json!({"detail":"The network table could not be downloaded."}),
            true,
        ),
        (
            json!({"asn":{"present":true,"age_seconds":10,"rows":20,"extra":"ignored"}}),
            200,
            json!({"present":true,"age_seconds":10,"rows":20,"download_enabled":true}),
            true,
        ),
    ] {
        assert_eq!(
            request(&app, &fixture, Some("owner"), "POST", REFRESH, Value::Null).await,
            (
                status,
                expected,
                attempted.then_some(RefreshIntent { uid: 0 })
            )
        );
    }
}

#[tokio::test]
async fn defaults_validation_and_unknown_workers() {
    let app = routes();
    let f = fixture();
    for (path, code, message) in [
        (
            "/api/activity/container?days=5",
            400,
            "container is required",
        ),
        (
            "/api/activity/container?container=x&days=5",
            400,
            "days must be 1, 7 or 30",
        ),
        (
            "/api/activity/summary?days=0",
            400,
            "days must be 1, 7 or 30",
        ),
        (
            "/api/activity/container?container=x",
            404,
            "Worker not found",
        ),
        (
            "/api/activity/container?container=x&worker_id=3",
            404,
            "Worker not found",
        ),
    ] {
        assert_eq!(
            request(&app, &f, Some("owner"), "GET", path, Value::Null).await,
            (code, json!({"detail":message}), None)
        );
    }
    let (status, errors, _) = request(
        &app,
        &f,
        Some("owner"),
        "POST",
        SETTINGS,
        json!({"enabled":"maybe"}),
    )
    .await;
    assert_eq!(status, 422);
    assert_eq!(errors["detail"][0]["loc"], json!(["body", "worker_id"]));
    assert_eq!(errors["detail"][1]["type"], "bool_parsing");
    assert_eq!(
        request(
            &app,
            &f,
            Some("owner"),
            "POST",
            DELETE,
            json!({"worker_id":4})
        )
        .await
        .0,
        404
    );
    for (role, path, key) in [
        (Some("owner"), "/api/audit?limit=bad", "limit"),
        (None, "/api/audit?limit=bad", "limit"),
        (Some("viewer"), "/api/activity/summary?days=bad", "days"),
    ] {
        let (status, errors, _) = request(&app, &f, role, "GET", path, Value::Null).await;
        assert_eq!(status, 422);
        assert_eq!(errors["detail"][0]["loc"], json!(["query", key]));
    }
}

#[tokio::test]
async fn caps_apply_after_sorting_and_alert_limit_precedes_kind_filter() {
    let mut f = fixture();
    f["activity_hourly"] = Value::Array(
        (0..51)
            .map(|n| {
                json!({
                    "worker_id":2,"container":"demo","hour":169200,
                    "dim":"port","value":n.to_string(),"sightings":n
                })
            })
            .collect(),
    );
    f["activity_dest_raw"] = Value::Array(
        (1..=2001)
            .map(|n| {
                json!({
                    "worker_id":2,"container":"demo","window_end":169500,
                    "dir":"out","proto":"tcp","ip":"192.0.2.10","port":443,"class":"public","seen":n
                })
            })
            .collect(),
    );
    f["alerts"] = Value::Array(
        (0..=500)
            .map(|id| {
                json!({
                    "id":id,"kind":if id == 0 { "activity_old" } else { "other" },
                    "subject":"west:demo","created_at":"1970-01-02 00:00:00"
                })
            })
            .collect(),
    );
    let app = routes();
    let summary = owner(&app, &f, SUMMARY, Value::Null).await;
    let row = &summary["workers"][0]["containers"][0];
    assert_eq!(row["alerts"], 0);
    assert_eq!(row["top_ports"].as_array().unwrap().len(), 5);
    assert_eq!(row["top_ports"][0], json!(["50", 50]));
    let detail = owner(&app, &f, DETAIL, Value::Null).await;
    assert_eq!(detail["dims"]["port"].as_array().unwrap().len(), 50);
    assert_eq!(detail["raw"].as_array().unwrap().len(), 2000);
    assert_eq!(detail["raw"][1999]["seen"], 2);
}

#[tokio::test]
async fn unauthenticated_invalid_write_bodies_return_422_before_auth() {
    let app = routes();
    let f = fixture();
    for (role, path, body, expected_keys) in [
        (None, SETTINGS, json!({}), vec!["worker_id", "enabled"]),
        (
            Some("viewer"),
            SETTINGS,
            json!({}),
            vec!["worker_id", "enabled"],
        ),
        (None, DELETE, json!({}), vec!["worker_id"]),
        (Some("reader"), DELETE, json!({}), vec!["worker_id"]),
    ] {
        let (status, errors, intent) = request(&app, &f, role, "POST", path, body).await;
        assert_eq!(status, 422, "{role:?} {path} {errors}");
        assert_eq!(intent, None);
        let locs: Vec<_> = errors["detail"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["loc"].clone())
            .collect();
        let expected: Vec<_> = expected_keys
            .into_iter()
            .map(|k| json!(["body", k]))
            .collect();
        assert_eq!(locs, expected);
    }
    for (role, path, body, expected_status) in [
        (None, SETTINGS, json!({"worker_id":2,"enabled":true}), 401),
        (
            Some("viewer"),
            SETTINGS,
            json!({"worker_id":2,"enabled":true}),
            403,
        ),
        (None, DELETE, json!({"worker_id":2}), 401),
        (Some("reader"), DELETE, json!({"worker_id":2}), 403),
    ] {
        let (status, _, _) = request(&app, &f, role, "POST", path, body).await;
        assert_eq!(status, expected_status, "{role:?} {path}");
    }
}
