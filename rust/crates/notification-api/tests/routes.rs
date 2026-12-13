//! Tower replays against a fresh synthetic server schema for each case.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use cashpilot_notification_api::{Caller, Clock, Fixture, routes};
use cashpilot_notification_store::{Alert, Error, Store};
use cashpilot_notifications::{Channels, LocalTime, Preferences};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::{TempDir, tempdir};
use tower::ServiceExt;

const SETTINGS: &str = "/api/notifications";
const BELL: &str = "/api/collector-alerts";
const OWNER: Caller = Caller::Owner {
    uid: 7,
    name: "sample",
};

fn database() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (dir, Connection::open(path).unwrap())
}

fn fixture() -> Fixture {
    Fixture::new(Clock {
        utc: "2026-11-24T01:00:00Z".parse().unwrap(),
        local: Some((LocalTime::new(1, 2, 0).unwrap(), "Europe/Madrid".into())),
        last_run_age_seconds: 1500,
        interval_minutes: 10,
    })
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    caller: Option<Caller>,
    body: &str,
) -> Response {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(role) = caller {
        req.extensions_mut().insert(role);
    }
    app.clone().oneshot(req).await.unwrap()
}

async fn payload(response: Response, expected: StatusCode) -> Value {
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap()).unwrap()
}

async fn get(app: &Router, path: &str, role: Caller) -> Value {
    payload(
        request(app, "GET", path, Some(role), "").await,
        StatusCode::OK,
    )
    .await
}

#[test]
fn refuses_unmigrated_connections() {
    assert!(matches!(
        routes(Connection::open_in_memory().unwrap(), fixture()),
        Err(Error::UnsupportedSchema)
    ));
}

#[tokio::test]
async fn guards_run_before_body_parsing_and_default_to_no_access() {
    let (_dir, db) = database();
    let app = routes(db, fixture()).unwrap();
    for (caller, code, detail) in [
        (None, StatusCode::UNAUTHORIZED, "Not authenticated"),
        (
            Some(Caller::Reader),
            StatusCode::FORBIDDEN,
            "Read-only token",
        ),
        (
            Some(Caller::Fleet),
            StatusCode::FORBIDDEN,
            "The fleet key only enrolls workers",
        ),
        (
            Some(Caller::Viewer),
            StatusCode::FORBIDDEN,
            "Owner access required",
        ),
        (
            Some(Caller::Writer),
            StatusCode::FORBIDDEN,
            "Owner access required",
        ),
    ] {
        for (method, path) in [("GET", SETTINGS), ("PUT", SETTINGS), ("GET", BELL)] {
            if path == BELL && matches!(caller, Some(Caller::Viewer | Caller::Writer)) {
                continue;
            }
            let response = request(&app, method, path, caller, "{").await;
            assert_eq!(payload(response, code).await, json!({"detail":detail}));
        }
    }
    assert_eq!(
        get(&app, BELL, Caller::Viewer).await,
        json!({
            "alerts": [], "badge_off": [], "collected": false,
            "last_run_age_seconds": 1500, "collection_stale": false
        })
    );
}

#[tokio::test]
async fn normalized_save_is_audited_visible_to_the_bell_and_survives_reopen() {
    let (dir, mut db) = database();
    let mut data = fixture();
    data.channels = Channels {
        ntfy: true,
        webhook: false,
        telegram: true,
    };
    Store::new(&mut db, &data.masks)
        .unwrap()
        .record_alert(&Alert::new("payout", "sample", "review"), data.clock.utc)
        .unwrap();
    let app = routes(db, data).unwrap();
    let defaults = get(&app, SETTINGS, OWNER).await;
    assert_eq!(defaults["settings"], json!(Preferences::default()));
    assert_eq!(defaults["channels"], json!(["ntfy", "telegram"]));
    assert_eq!(defaults["timezone"], "Europe/Madrid");
    assert_eq!(defaults["quiet_now"], true);
    let groups = defaults["groups"].as_array().unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|g| g["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "reminders",
            "payouts",
            "collection",
            "slowed",
            "fleet",
            "activity"
        ]
    );
    assert_eq!(
        groups[1],
        json!({"id":"payouts","family":"money","bell":true,
        "label":"Payout questions","example":"A balance dropped: was this a payout?"})
    );
    let raw = json!({"kinds":{"payouts":{"badge":false,"push":false}},
        "quiet":{"days":[6,0,6]}, "unknown":1, "channels":[]});
    let response = request(&app, "PUT", SETTINGS, Some(OWNER), &raw.to_string()).await;
    let saved = payload(response, StatusCode::OK).await;
    assert_eq!(
        saved["settings"]["kinds"]["payouts"],
        raw["kinds"]["payouts"]
    );
    assert_eq!(
        saved["settings"]["kinds"]["fleet"],
        json!({"push":true,"badge":true})
    );
    assert_eq!(saved["settings"]["quiet"]["days"], json!([0, 6]));
    assert!(saved["settings"].get("unknown").is_none());
    assert_eq!(saved["channels"], defaults["channels"]);
    assert_eq!(saved["quiet_now"], true); // Tuesday morning belongs to Monday.
    assert_eq!(get(&app, SETTINGS, Caller::Admin).await, saved);
    let bell = get(&app, BELL, Caller::Writer).await;
    assert_eq!(bell["badge_off"], json!(["payout"]));
    assert_eq!(
        bell["alerts"],
        json!([{"kind":"payout","platform":"sample","error":"review"}])
    );
    drop(app);

    let db = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let audits: i64 = db.query_row(
        "SELECT count(*) FROM audit_events WHERE action='notifications_saved' AND target='notifications'
         AND outcome='ok' AND actor='sample' AND actor_uid=7 AND created_at='2026-11-24 01:00:00'",
        [], |r| r.get(0)).unwrap();
    assert_eq!(audits, 1);
    let mut data = fixture();
    data.clock.local = None;
    let app = routes(db, data).unwrap();
    let reopened = get(&app, SETTINGS, OWNER).await;
    assert_eq!(reopened["settings"], saved["settings"]);
    assert_eq!(reopened["timezone"], "UTC");
    assert_eq!(reopened["quiet_now"], false);
    let reset = payload(
        request(&app, "PUT", SETTINGS, Some(Caller::Admin), "{}").await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(reset["settings"], defaults["settings"]);
    assert_eq!(get(&app, BELL, OWNER).await["badge_off"], json!([]));
}

#[tokio::test]
async fn bad_input_and_failed_audit_leave_settings_unchanged() {
    let (dir, db) = database();
    db.execute_batch(
        "INSERT INTO config(key,value) VALUES ('notifications','broken');
        CREATE TRIGGER refuse BEFORE INSERT ON audit_events
        BEGIN SELECT RAISE(ABORT, 'private fixture failure'); END;",
    )
    .unwrap();
    let app = routes(db, fixture()).unwrap();
    let original = get(&app, SETTINGS, OWNER).await;
    assert_eq!(original["settings"], json!(Preferences::default()));
    for (raw, detail) in [
        ("", "Expecting value: line 1 column 1 (char 0)"),
        ("{", "Invalid JSON"),
        ("null", "settings must be an object"),
        (
            r#"{"kinds":{"payouts":{"push":1}}}"#,
            "kinds.payouts.push must be true or false",
        ),
        (r#"{"quiet":{"from":"9:00"}}"#, "quiet.from must be HH:MM"),
        (
            r#"{"quiet":{"days":[true]}}"#,
            "quiet.days must be a list of weekday numbers",
        ),
    ] {
        let response = request(&app, "PUT", SETTINGS, Some(OWNER), raw).await;
        assert_eq!(
            payload(response, StatusCode::BAD_REQUEST).await,
            json!({"detail":detail})
        );
    }
    let response = request(
        &app,
        "PUT",
        SETTINGS,
        Some(OWNER),
        r#"{"quiet":{"on":false}}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap().as_ref(),
        b"Internal Server Error"
    );
    assert_eq!(get(&app, SETTINGS, OWNER).await, original);
    let db = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let raw: String = db
        .query_row(
            "SELECT value FROM config WHERE key='notifications'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, "broken");
}

#[tokio::test]
async fn restored_bell_keeps_distinct_focus_targets_and_hides_private_fields() {
    let (_dir, mut db) = database();
    let mut data = fixture();
    data.clock.last_run_age_seconds += 1;
    let mut store = Store::new(&mut db, &data.masks).unwrap();
    store.record_collection_attempt(false).unwrap();
    let long = "ñ".repeat(201);
    let mut alert = Alert::new("collector", "demo", &long);
    alert.category = Some("auth");
    for row in [
        alert,
        Alert::new("stall", "demo@1", "first"),
        Alert::new("stall", "demo@2", "second"),
        Alert::new("activity_lan", "box:demo", "activity"),
    ] {
        store.record_alert(&row, data.clock.utc).unwrap();
    }
    let app = routes(db, data).unwrap();
    let bell = get(&app, BELL, Caller::Viewer).await;
    assert_eq!(bell["collected"], true);
    assert_eq!(bell["collection_stale"], true);
    assert_eq!(bell["last_run_age_seconds"], 1501);
    let alerts = bell["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 4);
    assert_eq!(
        alerts[0],
        json!({"kind":"stall", "platform":"demo", "error":"second",
        "focus_id":format!("{:x}",Sha256::digest(b"stall:demo@2"))})
    );
    assert_ne!(alerts[0]["focus_id"], alerts[1]["focus_id"]);
    assert_eq!(
        alerts[2],
        json!({"kind":"collector","platform":"demo","category":"auth",
        "error":format!("{}...", "ñ".repeat(200))})
    );
    assert_eq!(alerts[3]["platform"], "collection");
    let owner = get(&app, BELL, OWNER).await;
    assert_eq!(
        owner["alerts"][4],
        json!({"kind":"activity_lan","platform":"demo","error":"activity"})
    );
    assert_eq!(get(&app, BELL, Caller::Writer).await, bell);
}

#[tokio::test]
async fn filtered_restored_alert_keeps_other_focus_ids() {
    // Python carries each restored entry's client_id with the entry, so
    // dropping the "collection" worker alert leaves box2's focus untouched.
    let (_dir, mut db) = database();
    let data = fixture();
    let mut store = Store::new(&mut db, &data.masks).unwrap();
    for row in [
        Alert::new("worker", "collection", "offline"),
        Alert::new("worker", "box2", "offline"),
    ] {
        store.record_alert(&row, data.clock.utc).unwrap();
    }
    store.record_collection_attempt(false).unwrap();
    let app = routes(db, data).unwrap();
    let bell = get(&app, BELL, Caller::Viewer).await;
    let alerts = bell["alerts"].as_array().unwrap();
    assert!(
        alerts
            .iter()
            .all(|a| a["kind"] != "worker" || a["platform"] != "collection")
    );
    let box2 = alerts.iter().find(|a| a["platform"] == "box2").unwrap();
    assert_eq!(
        box2["focus_id"],
        json!(format!("{:x}", Sha256::digest(b"worker:box2")))
    );
}

#[tokio::test]
async fn extra_fields_and_reminders_are_projected_by_role() {
    let (_dir, db) = database();
    let mut data = fixture();
    data.alerts = vec![
        json!({"platform":"demo","error":"unclassified","private":"omit"}),
        json!({"kind":"notice","platform":"demo","error":"link synthetic-device-1234",
            "devices":[{"id":"synthetic-device-1234","masked":"...1234","url":"/sample","private":"omit"}],
            "device_steps":"Sample steps"}),
        json!({"kind":"missing","platform":"demo","everywhere":false,
            "boxes":[{"worker_id":5,"name":"Box","private":"omit"}]}),
        json!({"kind":"account_disabled","platform":"sample"}),
        json!({"kind":"image_update","platform":"worker","focus_target":"internal"}),
        json!({"kind":"activity_spike","platform":"worker"}),
    ];
    data.reminders = vec![
        json!({"category":"deadline","platform":"demo","error":"due","slug":"demo","can_done":true}),
        json!({"category":"claim","platform":"sample","error":"paused","slug":"sample"}),
        json!({"category":"tax_export","year":2025,"phase":"closed"}),
    ];
    let app = routes(db, data).unwrap();
    let viewer = get(&app, BELL, Caller::Viewer).await;
    let alerts = viewer["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 5);
    assert_eq!(
        alerts[0],
        json!({"kind":"collector","platform":"demo","error":"unclassified"})
    );
    assert_eq!(
        alerts[1],
        json!({"kind":"notice","platform":"demo","error":"link ...1234"})
    );
    assert_eq!(alerts[2]["boxes"], json!([{"worker_id":5,"name":"Box"}]));
    assert_eq!(alerts[3]["name"], "sample");
    assert_eq!(alerts[3]["support_url"], "");
    assert_eq!(alerts[4]["category"], "deadline");
    assert_eq!(viewer["collected"], false);
    let admin = get(&app, BELL, Caller::Admin).await;
    assert!(!admin.to_string().contains("synthetic-device"));
    assert_eq!(admin["alerts"][4]["kind"], "image_update");
    assert_eq!(admin["alerts"][5]["kind"], "activity_spike");
    assert_eq!(admin["alerts"][7]["category"], "claim");
    assert_eq!(admin["alerts"][8]["year"], 2025);
    let owner = get(&app, BELL, OWNER).await;
    assert_eq!(
        owner["alerts"][1]["devices"][0]["id"],
        "synthetic-device-1234"
    );
    assert_eq!(owner["alerts"][1]["device_steps"], "Sample steps");
    assert!(!owner.to_string().contains("omit"));
    assert!(!owner.to_string().contains("internal"));
}

#[tokio::test]
async fn method_and_trailing_slash_behavior() {
    let (_dir, db) = database();
    let app = routes(db, fixture()).unwrap();
    for (method, path) in [("HEAD", SETTINGS), ("POST", SETTINGS), ("PUT", BELL)] {
        let response = request(&app, method, path, None, "").await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET");
    }
    let redirect = request(&app, "PUT", "/api/notifications/?v=1", None, "").await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redirect.headers()[header::LOCATION],
        "/api/notifications?v=1"
    );
    let unknown = request(&app, "GET", "/api/alerts", Some(OWNER), "").await;
    assert_eq!(
        payload(unknown, StatusCode::NOT_FOUND).await,
        json!({"detail":"Not Found"})
    );
}
