//! What the hub and the device commands tell the window, what they keep when a write fails,
//! and how the fleet code uses the app's store.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::traits::{ContainerError, FakeContainerRuntime};
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeCatalogProvider, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
    NoopEventSink, StartupOptions,
};
use cashpilot_desktop_fleet::{
    FleetCopies, FleetDb, FleetDevice, HubState, LiveReading, acquire_heartbeat_turn,
    acquire_heartbeat_turn_async, add_fleet_device, after_remote_remove, db, hub_router,
    list_fleet_devices, remove_fleet_device, stored_containers, sweep_fleet, upsert_fleet_device,
    worker_targets,
};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_store_desktop::Store;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const KEY: [u8; 32] = [5u8; 32];
const SHARED: &str = "shared-key";

fn open(dir: &Path) -> Connection {
    Connection::open(dir.join(cashpilot_store_desktop::DATABASE_NAME)).unwrap()
}

/// A hub on its own database, with what it told the window.
struct Hub {
    dir: TempDir,
    app: axum::Router,
    copies: Arc<FleetCopies>,
    announced: Arc<AtomicUsize>,
    errors: Arc<Mutex<Vec<String>>>,
}

impl Hub {
    fn new() -> Self {
        Self::with(|hub| hub)
    }

    fn with(change: impl FnOnce(HubState) -> HubState) -> Self {
        let dir = TempDir::new().unwrap();
        drop(Store::open(dir.path()).unwrap());
        let announced = Arc::new(AtomicUsize::new(0));
        let errors = Arc::new(Mutex::new(Vec::new()));
        let (a, e) = (Arc::clone(&announced), Arc::clone(&errors));
        let copies = Arc::new(
            FleetCopies::new()
                .with_announce(Arc::new(move || {
                    a.fetch_add(1, Ordering::SeqCst);
                }))
                .with_emit_error(Arc::new(move |scope: &str, err: &str| {
                    e.lock().unwrap().push(format!("{scope}: {err}"));
                })),
        );
        let conn = Arc::new(Mutex::new(open(dir.path())));
        let key = Some(Secret::new(SHARED.to_owned()));
        let hub = HubState::new(conn, KEY, true, true, key)
            .with_test_remote_addr("192.168.1.50:51000".parse().unwrap())
            .with_fleet_copies(Arc::clone(&copies));
        let state = Arc::new(change(hub));
        Self {
            dir,
            app: hub_router(state),
            copies,
            announced,
            errors,
        }
    }

    fn conn(&self) -> Connection {
        open(self.dir.path())
    }

    /// How often the window was told since the last call.
    fn news(&self) -> usize {
        self.announced.swap(0, Ordering::SeqCst)
    }

    fn errors(&self) -> Vec<String> {
        std::mem::take(&mut self.errors.lock().unwrap())
    }

    async fn beat(&self, key: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::post("/api/workers/heartbeat")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {key}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The first heartbeat of a worker: its id and its key.
    async fn enrol(&self, name: &str, services: &[&str]) -> (i64, String) {
        let (status, body) = self.beat(SHARED, worker(name, services)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let key = body["worker_key"].as_str().unwrap().to_owned();
        (body["worker_id"].as_i64().unwrap(), key)
    }

    fn devices(&self) -> Vec<FleetDevice> {
        list_fleet_devices(&self.conn()).unwrap()
    }

    fn set_last_seen(&self, name: &str, ago: Duration) {
        let seen = (Utc::now() - ago).to_rfc3339();
        let changed = self.conn().execute(
            "UPDATE fleet_devices SET last_seen=?1 WHERE name=?2",
            [seen.as_str(), name],
        );
        assert_eq!(changed.unwrap(), 1);
    }

    /// From now on a write of `columns` fails.
    fn break_writes_of(&self, columns: &str) {
        self.conn()
            .execute_batch(&format!(
                "CREATE TRIGGER broken BEFORE UPDATE OF {columns} ON fleet_devices \
                 BEGIN SELECT RAISE(ABORT, 'broken write'); END"
            ))
            .unwrap();
    }

    fn repair(&self) {
        self.conn().execute_batch("DROP TRIGGER broken").unwrap();
    }
}

fn worker(name: &str, services: &[&str]) -> Value {
    let containers: Vec<Value> = services
        .iter()
        .map(|slug| json!({"slug": slug, "status": "running", "instance": 1}))
        .collect();
    json!({
        "name": name,
        "url": "http://192.168.1.80:8081",
        "client_id": format!("cid-{name}"),
        "containers": containers,
        "system_info": {"arch": "x86_64", "os": "linux"},
    })
}

fn device(name: &str, kind: &str, status: &str, last_seen: &str, services: &[&str]) -> FleetDevice {
    FleetDevice {
        name: name.to_owned(),
        kind: kind.to_owned(),
        status: status.to_owned(),
        last_seen: last_seen.to_owned(),
        services: services.iter().map(|s| (*s).to_owned()).collect(),
        ..FleetDevice::default()
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_heartbeat_tells_the_window_only_about_a_change() {
    let hub = Hub::new();
    let (_, key) = hub.enrol("garage", &["honeygain", "earnapp"]).await;
    assert_eq!(hub.news(), 1, "a new device");
    // From the first heartbeat with its own key it takes commands: a button of the window.
    let same = worker("garage", &["honeygain", "earnapp"]);
    hub.break_writes_of("key_confirmed");
    hub.beat(&key, same.clone()).await;
    assert_eq!(hub.news(), 0, "not saved, so no command goes to it yet");
    assert_eq!(hub.errors().len(), 1);
    hub.repair();
    hub.beat(&key, same).await;
    assert_eq!(hub.news(), 1, "it takes commands now");
    for (services, news, why) in [
        (&["honeygain", "earnapp"][..], 0, "the same again"),
        (&["earnapp", "honeygain", "earnapp"], 0, "only the order"),
        (&["earnapp"], 1, "one service less"),
    ] {
        hub.beat(&key, worker("garage", services)).await;
        assert_eq!(hub.news(), news, "{why}");
    }
    // Stored as online, but the window already shows it as offline.
    hub.set_last_seen("garage", 10 * MINUTE);
    hub.beat(&key, worker("garage", &["earnapp"])).await;
    assert_eq!(hub.news(), 1, "back online");
    assert_eq!(hub.errors(), Vec::<String>::new());
}

/// The device and its key are one write: with a device whose key was lost, the worker could
/// never report again.
#[tokio::test]
async fn a_key_that_cannot_be_saved_leaves_no_device() {
    let hub = Hub::new();
    hub.break_writes_of("api_key_hash");
    let (status, body) = hub.beat(SHARED, worker("garage", &["honeygain"])).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({"error": "could not issue worker key"}));
    assert!(hub.devices().is_empty(), "half a device is left");
    assert_eq!(hub.news(), 0);
    let errors = hub.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("fleet-heartbeat: ") && errors[0].contains("broken write"));

    hub.repair();
    hub.enrol("garage", &["honeygain"]).await;
    assert_eq!((hub.devices().len(), hub.news()), (1, 1));
}

/// The report is an extra: without it the heartbeat still counts.
#[tokio::test]
async fn a_report_that_cannot_be_saved_is_told_and_costs_nothing() {
    let hub = Hub::new();
    let (_, key) = hub.enrol("garage", &["honeygain"]).await;
    hub.break_writes_of("report");
    let (status, _) = hub.beat(&key, worker("garage", &["earnapp"])).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hub.devices()[0].services, ["earnapp"]);
    let errors = hub.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("fleet-heartbeat: "));
}

/// A heartbeat that was not saved held nothing back, so the removal still waits for the next.
#[tokio::test]
async fn a_removal_outlives_a_heartbeat_that_was_not_saved() {
    let hub = Hub::new();
    let (id, key) = hub.enrol("garage", &["honeygain"]).await;
    after_remote_remove(&hub.conn(), &hub.copies, id, "honeygain");
    hub.break_writes_of("last_seen");
    let stale = worker("garage", &["honeygain"]);
    let (status, body) = hub.beat(&key, stale.clone()).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({"error": "could not record heartbeat"}));
    assert!(hub.copies.is_removed(id, "honeygain"));

    hub.repair();
    let (status, _) = hub.beat(&key, stale).await;
    assert_eq!(status, StatusCode::OK);
    assert!(hub.devices()[0].services.is_empty(), "the copy came back");
    assert!(!hub.copies.is_removed(id, "honeygain"));
}

/// An address that a device had an hour ago may belong to somebody else now.
#[tokio::test]
async fn the_exits_leave_out_a_device_that_is_silent_for_long() {
    let own = Arc::new(|| "1.1.1.1".to_owned());
    let hub = Hub::with(|hub| hub.with_own_egress_fn(own));
    let with_exit = |name: &str, ip: &str| {
        let mut body = worker(name, &[]);
        body["system_info"]["egress_ip"] = json!(ip);
        body
    };
    hub.beat(SHARED, with_exit("attic", "8.8.4.4")).await;
    hub.beat(SHARED, with_exit("garage", "8.8.8.8")).await;
    let exits = async |ago| {
        hub.set_last_seen("attic", ago);
        let (_, body) = hub.beat(SHARED, with_exit("garage", "8.8.8.8")).await;
        body["fleet_exits"].clone()
    };
    // Offline for some minutes says nothing about the address.
    assert_eq!(
        exits(50 * MINUTE).await,
        json!(["1.1.1.1", "8.8.4.4", "8.8.8.8"])
    );
    assert_eq!(exits(61 * MINUTE).await, json!(["1.1.1.1", "8.8.8.8"]));
}

#[tokio::test]
async fn adding_and_removing_a_device_tells_the_window_when_copies_go() {
    let hub = Hub::new();
    let conn = hub.conn();
    let now = Utc::now();
    let add = |name: &str| {
        let values = BTreeMap::from([("name".to_owned(), name.to_owned())]);
        add_fleet_device(&conn, &hub.copies, &values, now).unwrap();
        hub.news()
    };
    assert_eq!(add("new"), 0, "a new device is offline and has no copy");

    let seen = now.to_rfc3339();
    let old = (now - 10 * MINUTE).to_rfc3339();
    for (name, seen, services, news) in [
        ("busy", &seen, &["honeygain"][..], 1),
        ("idle", &seen, &[], 0),
        ("silent", &old, &["honeygain"], 0),
    ] {
        upsert_fleet_device(&conn, device(name, "worker", "online", seen, services)).unwrap();
        assert_eq!(add(name), news, "{name}");
    }

    let id = hub.devices()[0].id;
    remove_fleet_device(&conn, &hub.copies, id).unwrap();
    assert_eq!(hub.news(), 1);
    assert!(hub.devices().iter().all(|d| d.id != id));
    assert!(remove_fleet_device(&conn, &hub.copies, 0).is_err());
    assert_eq!(hub.news(), 0);
}

#[tokio::test]
async fn the_sweep_turns_a_silent_device_offline_once() {
    let hub = Hub::new();
    hub.enrol("garage", &["honeygain"]).await;
    hub.set_last_seen("garage", 10 * MINUTE);
    let sweep = || sweep_fleet(&hub.conn(), &hub.copies, 180, 2700, 3600);
    assert_eq!(sweep(), Ok((1, 0)));
    assert_eq!(sweep(), Ok((0, 0)));
    assert_eq!(hub.devices()[0].status, "offline");
}

/// A database whose next write takes until the test lets it go on.
struct SlowDb {
    conn: Mutex<Connection>,
    entered: Mutex<mpsc::Sender<()>>,
    let_go: Mutex<mpsc::Receiver<()>>,
}

impl FleetDb for SlowDb {
    fn read_step(&self, step: db::DbStep<'_>) -> Result<(), String> {
        self.conn.read_step(step)
    }

    fn write_step(&self, step: db::DbStep<'_>) -> Result<(), String> {
        self.entered.lock().unwrap().send(()).unwrap();
        let _ = self
            .let_go
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20));
        self.conn.write_step(step)
    }
}

/// A device that reports right now is not a silent one.
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_waits_for_a_heartbeat_that_is_being_written() {
    let hub = Hub::new();
    let (_, key) = hub.enrol("garage", &["honeygain"]).await;
    hub.set_last_seen("garage", 10 * MINUTE);
    let (entered_tx, entered) = mpsc::channel();
    let (let_go, let_go_rx) = mpsc::channel();
    let slow = SlowDb {
        conn: Mutex::new(hub.conn()),
        entered: Mutex::new(entered_tx),
        let_go: Mutex::new(let_go_rx),
    };
    let shared = Some(Secret::new(SHARED.to_owned()));
    let state = HubState::new(Arc::new(slow), KEY, true, false, shared)
        .with_test_remote_addr("192.168.1.50:51000".parse().unwrap())
        .with_fleet_copies(Arc::clone(&hub.copies));
    let req = Request::post("/api/workers/heartbeat")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::from(worker("garage", &["honeygain"]).to_string()))
        .unwrap();
    let beat = tokio::spawn(hub_router(Arc::new(state)).oneshot(req));
    entered.recv_timeout(Duration::from_secs(20)).unwrap();
    let (begun_tx, begun) = mpsc::channel();
    let sweep = {
        let (conn, copies) = (hub.conn(), Arc::clone(&hub.copies));
        std::thread::spawn(move || {
            begun_tx.send(()).unwrap();
            sweep_fleet(&conn, &copies, 180, 2700, 3600)
        })
    };
    begun.recv_timeout(Duration::from_secs(20)).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sweep.is_finished(), "the sweep did not wait");
    let_go.send(()).unwrap();
    assert_eq!(beat.await.unwrap().unwrap().status(), StatusCode::OK);
    assert_eq!(sweep.join().unwrap(), Ok((0, 0)));
    assert_eq!(hub.devices()[0].status, "online");
}

// ---------------------------------------------------------------------------
// GET /metrics

const HERE: &str = "127.0.0.1:50000";

async fn metrics(from: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    metrics_with("GET", from, headers).await
}

async fn metrics_with(method: &str, from: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let peer: SocketAddr = from.parse().unwrap();
    let hub = Hub::with(|hub| {
        hub.with_test_remote_addr(peer)
            .with_metrics_body(Arc::new(|| "cashpilot_up 1\n".to_owned()))
    });
    let mut req = Request::builder().method(method).uri("/metrics");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let resp = hub
        .app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn metrics_are_for_this_computer_with_the_fleet_key() {
    let bearer = format!("Bearer {SHARED}");
    let key = [("authorization", bearer.as_str())];
    for here in [HERE, "[::1]:50000", "[::ffff:127.0.0.1]:50000"] {
        let (status, body) = metrics(here, &key).await;
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::OK, "cashpilot_up 1\n")
        );
    }
    for wrong in [&[][..], &[("authorization", "Bearer other")]] {
        let (status, body) = metrics(HERE, wrong).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!body.contains("cashpilot_up"));
    }
}

#[tokio::test]
async fn metrics_refuse_another_computer_also_with_the_key() {
    let bearer = format!("Bearer {SHARED}");
    for claim in [
        ("x-forwarded-for", "127.0.0.1"),
        ("x-real-ip", "127.0.0.1"),
        ("forwarded", "for=127.0.0.1"),
        ("host", "localhost"),
    ] {
        let headers = [("authorization", bearer.as_str()), claim];
        let (status, body) = metrics("192.168.1.50:51000", &headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{claim:?}");
        assert!(!body.contains("cashpilot_up"));
    }
}

/// As in Go, the method comes first: also another computer gets this answer.
#[tokio::test]
async fn metrics_are_only_read() {
    let bearer = format!("Bearer {SHARED}");
    let key = [("authorization", bearer.as_str())];
    for from in [HERE, "192.168.1.50:51000"] {
        for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
            let (status, body) = metrics_with(method, from, &key).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {from}");
            assert_eq!(body, r#"{"error":"method not allowed"}"#);
        }
        // An answer to HEAD has no body.
        let (status, _) = metrics_with("HEAD", from, &key).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "HEAD {from}");
    }
}

// ---------------------------------------------------------------------------
// The workers of the deploy form

#[tokio::test]
async fn the_deploy_form_lists_the_workers_and_why_one_takes_nothing() {
    let hub = Hub::new();
    // Only a worker that came back with its own key takes commands.
    let (_, key) = hub.enrol("garage", &["honeygain"]).await;
    let (status, _) = hub.beat(&key, worker("garage", &["honeygain"])).await;
    assert_eq!(status, StatusCode::OK);
    hub.enrol("cellar", &[]).await;
    hub.enrol("attic", &[]).await;
    hub.set_last_seen("attic", 10 * MINUTE);
    let conn = hub.conn();
    let now = Utc::now();
    let phone = device("phone", "mobile", "online", &now.to_rfc3339(), &[]);
    upsert_fleet_device(&conn, phone).unwrap();

    let targets = worker_targets(&conn, &KEY, false, true, now).unwrap();
    let seen: Vec<_> = targets
        .iter()
        .map(|t| (t.name.as_str(), t.online, t.reason.is_empty()))
        .collect();
    let want = [
        ("garage", true, true),
        ("cellar", true, false),
        ("attic", false, false),
    ];
    assert_eq!(seen, want);
    assert_eq!(targets[0].services, ["honeygain"]);
    for (joined, server_on) in [(true, true), (false, false)] {
        let none = worker_targets(&conn, &KEY, joined, server_on, now).unwrap();
        assert!(none.is_empty(), "this computer sends no commands");
    }
}

// ---------------------------------------------------------------------------
// The live reading of a heartbeat

#[tokio::test]
async fn a_live_reading_asks_the_container_runtime() {
    let runtime = Arc::new(FakeContainerRuntime::default());
    let reading = LiveReading::from_runtime(Arc::clone(&runtime) as Arc<_>);
    assert!(runtime.calls().is_empty(), "read before the turn");
    assert!(
        reading
            .read(CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    runtime.set_failure(Some(ContainerError::Failed("engine gone".to_owned())));
    let failed = reading.read(CancellationToken::new()).await.unwrap_err();
    assert!(failed.contains("engine gone"), "{failed}");
}

#[test]
fn the_stored_copies_have_no_counters() {
    let dir = TempDir::new().unwrap();
    drop(Store::open(dir.path()).unwrap());
    let conn = open(dir.path());
    for (slug, status) in [
        ("honeygain", "running"),
        ("earnapp", "exited"),
        (" ", "running"),
    ] {
        conn.execute(
            "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
             VALUES(?1, 'c1', 'cashpilot-' || ?1, 'img', ?2, 'existing-docker', '', '')",
            [slug, status],
        )
        .unwrap();
    }
    assert_eq!(
        serde_json::to_value(stored_containers(&conn).unwrap()).unwrap(),
        json!([
            {"slug": "earnapp", "name": "cashpilot-earnapp", "status": "exited",
             "cpu_percent": null, "memory_mb": null, "net_rx_bytes": null, "net_tx_bytes": null},
            {"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running",
             "cpu_percent": null, "memory_mb": null, "net_rx_bytes": null, "net_tx_bytes": null},
        ])
    );
    conn.execute_batch("DROP TABLE deployments").unwrap();
    assert!(
        stored_containers(&conn).is_err(),
        "no copies and no answer are not the same"
    );
}

/// The other process may hold the turn for long. A stop must not wait for it.
#[tokio::test]
async fn a_stop_ends_the_wait_for_the_heartbeat_turn() {
    let dir = TempDir::new().unwrap();
    let lock = dir.path().join("heartbeat.lock");
    let held = acquire_heartbeat_turn(&lock, Duration::from_secs(1));
    assert!(held.acquired());
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let begun = Instant::now();
    let wait = acquire_heartbeat_turn_async(&lock, Duration::from_secs(45), &cancel);
    let (turn, ()) = tokio::join!(wait, async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    });
    assert!(!turn.acquired());
    assert!(begun.elapsed() < Duration::from_secs(20));
}

// ---------------------------------------------------------------------------
// The fleet code on the app's own store

fn desktop(dir: &Path) -> Arc<DesktopApp> {
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = DesktopApp::new(engines, Arc::new(NoopEventSink));
    app.startup(StartupOptions::new(dir)).unwrap();
    Arc::new(app)
}

fn names(db: &(impl FleetDb + ?Sized)) -> Vec<String> {
    let devices = db::read(db, list_fleet_devices).unwrap();
    devices.into_iter().map(|d| d.name).collect()
}

/// The same rules for the app and for a plain connection.
#[test]
fn a_failed_step_writes_nothing_and_keeps_its_text() {
    let dir = TempDir::new().unwrap();
    let app = desktop(dir.path());
    let plain = Mutex::new(open(&dir.path().join("data")));
    let both: [&dyn FleetDb; 2] = [app.as_ref(), &plain];
    for db in both {
        let failed = db::write(db, |c| {
            upsert_fleet_device(c, device("half", "worker", "offline", "", &[]))?;
            Err::<(), _>("the step says why".to_owned())
        });
        assert_eq!(failed.unwrap_err(), "the step says why");
        assert_eq!(names(db), Vec::<String>::new());
        let saved = db::write(db, |c| {
            upsert_fleet_device(c, device("whole", "worker", "offline", "", &[]))
        });
        assert!(saved.unwrap().id > 0);
        assert_eq!(names(db), ["whole"]);
        db::write(db, |c| {
            c.execute("DELETE FROM fleet_devices", [])
                .map_err(|e| e.to_string())
        })
        .unwrap();
    }
}

/// SQLite gives up after 250 ms. The store's own write path waits longer than that, for a
/// purge as for the other process.
#[test]
fn a_write_waits_for_a_purge() {
    let dir = TempDir::new().unwrap();
    let app = desktop(dir.path());
    let old = "2020-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
    app.with_store_mut(|s| {
        for day in 0..2 {
            let when = (old + chrono::Duration::days(day)).to_rfc3339();
            s.connection()
                .execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('old', 'a', 1.0, 'USD', ?1)",
                    [when],
                )
                .unwrap();
        }
    })
    .unwrap();
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let purge = app
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_, _, _| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(20));
                Ok(())
            })));
            s.purge_handle()
        })
        .unwrap();
    let purge = std::thread::spawn(move || purge.purge_old_data(400));
    entered.recv_timeout(Duration::from_secs(20)).unwrap();

    let writer = std::thread::spawn({
        let app = Arc::clone(&app);
        move || {
            db::write(app.as_ref(), |c| {
                upsert_fleet_device(c, device("garage", "worker", "offline", "", &[]))
            })
        }
    });
    std::thread::sleep(Duration::from_millis(450));
    release.send(()).unwrap();
    writer.join().unwrap().unwrap();
    purge.join().unwrap().unwrap();
    assert_eq!(names(app.as_ref()), ["garage"]);
}

/// The hub on the real app: its answer comes from the same store that the window reads.
#[tokio::test(flavor = "multi_thread")]
async fn the_hub_works_on_the_apps_store() {
    let dir = TempDir::new().unwrap();
    let app = desktop(dir.path());
    let key = Some(Secret::new(SHARED.to_owned()));
    let hub = HubState::new(Arc::clone(&app) as Arc<_>, KEY, true, false, key)
        .with_test_remote_addr("192.168.1.50:51000".parse().unwrap());
    let req = Request::post("/api/workers/heartbeat")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {SHARED}"))
        .body(Body::from(worker("garage", &["honeygain"]).to_string()))
        .unwrap();
    let resp = hub_router(Arc::new(hub)).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(names(app.as_ref()), ["garage"]);
}
