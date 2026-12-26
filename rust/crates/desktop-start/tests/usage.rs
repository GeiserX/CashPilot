//! The usage of the containers: read by the started app, kept, and shown.

mod support;

use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_usage::{UsageView, get_usage};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const ENGINE: &str = "ENGINE-1";
const DAY: i64 = 24 * 3600;

/// The next reading comes at once.
fn open(docker: &FakeDocker, dir: &Path) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.usage_every = Duration::from_millis(50);
    let app = with_parts(parts);
    let opts = options(dir, false);
    let on = Handle::current();
    app.desktop.start(opts, &on, &a_turn()).unwrap();
    app
}

impl Started {
    fn usage(&self, container: &str) -> UsageView {
        get_usage(self, 7, container).unwrap()
    }

    /// What `container` received and sent in the week.
    fn traffic(&self, container: &str) -> (i64, i64) {
        let usage = self.usage(container);
        assert_eq!(usage.container, container, "it has no row");
        let all = |of: &[Option<i64>]| of.iter().flatten().sum();
        (all(&usage.rx_bytes), all(&usage.tx_bytes))
    }

    /// What the state says about copies that have almost no traffic.
    async fn stalls(&self) -> Vec<Value> {
        let mut state = self.get_app_state().await.unwrap();
        self.desktop.fill_stalls(&mut state).unwrap();
        state.stalls
    }

    /// Wait for a reading that began after this call.
    async fn read_again(&self, docker: &FakeDocker) {
        let count = || {
            let all = docker.requests();
            // Both parts of a reading: the containers of this app, and those behind a proxy.
            all.iter().filter(|r| r.contains("containers/json")).count()
        };
        let before = count();
        until("another reading", || count() > before + 6).await;
    }
}

fn baselines(dir: &Path) -> i64 {
    let all = "SELECT count(*) FROM usage_counters";
    db(dir).query_row(all, [], |r| r.get(0)).unwrap()
}

/// The first reading is what the next ones are compared with, so its bytes are not counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_containers_use_is_kept_and_answered() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let (name, other) = ("cashpilot-earner", "cashpilot-other");
    docker.add(name, "earner", "running", json!({}));
    docker.set_traffic(name, 1_000, 2_000);
    docker.add(other, "other", "exited", json!({}));
    // A copy behind a proxy: its traffic is that of the tunnel, and it is one unit.
    let behind = |role: &str| {
        let mut labels = json!({"cashpilot.proxy": "3"});
        if !role.is_empty() {
            labels["cashpilot.role"] = json!(role);
        }
        json!({ "Labels": labels })
    };
    let (copy, tunnel) = ("cashpilot-other-p3", "cashpilot-other-p3-tunnel");
    docker.add(copy, "other", "running", behind(""));
    docker.add(tunnel, "other", "running", behind("tunnel"));
    docker.set_traffic(tunnel, 10, 20);

    let app = open(&docker, dir.path());
    until("the first reading", || baselines(dir.path()) == 2).await;
    docker.set_traffic(name, 6_000, 9_000);
    docker.set_traffic(tunnel, 40, 70);
    until("the traffic", || app.traffic(name).1 > 0).await;
    until("the traffic of the proxy", || app.traffic(copy).1 > 0).await;
    app.read_again(&docker).await;
    assert_eq!(app.traffic(name), (5_000, 7_000));
    assert_eq!(app.traffic(copy), (30, 50));

    let all = app.usage("");
    let seen = all.containers.iter();
    let seen: Vec<_> = seen.map(|c| (c.name.as_str(), &*c.service)).collect();
    assert_eq!(seen, [(name, "Earner"), (copy, "Other")]);
    let memory = app.usage(name).memory_mb.into_iter().flatten().next();
    assert_eq!(memory, Some(64.0));

    // The app ends while Docker still holds back a reading. Nothing of it is written.
    docker.hold("/stats");
    let nothing = tokio::spawn(async {});
    let before = app.traffic(name);
    docker.set_traffic(name, 7_000, 9_000);
    let rows = rows(dir.path());
    app.closes_during(&docker, "/stats", nothing).await;
    assert_eq!(before, (5_000, 7_000));
    assert_eq!(self::rows(dir.path()), rows);
}

/// Docker takes the connection and never answers. The app ends at once all the same, so the
/// background helper gives way to the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_that_hangs_does_not_hold_up_the_end_of_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = open(&docker, dir.path());
    app.in_order().await;
    app.read_again(&docker).await;
    docker.hang();
    let before = docker.requests().len();
    until("a reading that hangs", || docker.requests().len() > before).await;
    let began = std::time::Instant::now();
    app.close().await;
    let took = began.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
}

/// Every row, without the number of the readings.
fn rows(dir: &Path) -> Vec<(String, i64, Option<i64>, Option<i64>)> {
    let db = db(dir);
    let all = "SELECT container, hour, rx_bytes, tx_bytes FROM usage_hourly ORDER BY 1, 2";
    let mut all = db.prepare(all).unwrap();
    let all = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
    all.unwrap().map(Result::unwrap).collect()
}

/// The alert is in the bell and in the state, and both lose it when the copy sends again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_sends_almost_nothing_gets_an_alert_until_it_sends_again() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = open(&docker, dir.path());
    app.in_order().await;
    a_silent_copy(&docker, dir.path());
    app.bell_with(SILENT).await;
    let stalls = app.stalls().await;
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    let stall = &stalls[0];
    assert_eq!(stall["container"], SILENT);
    assert_eq!(
        (&stall["slug"], &stall["copy"]),
        (&json!("earner"), &json!(2))
    );
    assert!(stall["hours"].as_i64().unwrap() >= 12, "{stall}");
    let shown = app.get_app_state().await.unwrap().notifications;
    let said = |n: &&cashpilot_desktop_app::Notification| n.message.contains(SILENT);
    assert_eq!(shown.iter().filter(said).count(), 1, "{shown:?}");

    // Docker does not answer: nobody knows whether it is over.
    docker.set_down(true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(app.stalls().await.len(), 1);
    docker.set_down(false);

    let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
    for back in 0..2 {
        add_usage(dir.path(), SILENT, hour - back * 3600, 90_000_000);
    }
    app.bell_without(SILENT).await;
    assert_eq!(app.stalls().await, [json!(null); 0]);
    app.close().await;
}

/// The store of version 2.4.0 with its usage: what it has of the last weeks is shown as it is, and
/// what is too old goes away with the first reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_usage_of_an_earlier_version_is_shown_and_its_old_rows_go() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let store = include_bytes!("../../../compat/fixtures/desktop-240/cashpilot-desktop.db");
    std::fs::write(data.join("cashpilot-desktop.db"), store).unwrap();
    let now = chrono::Utc::now().timestamp();
    let hour = now / 3600 * 3600;
    let (recent, kept, old) = (hour - DAY, hour - 34 * DAY, hour - 36 * DAY);
    for (at, sent) in [(recent, 5_000), (kept, 600), (old, 70)] {
        add_usage(dir.path(), BUSY, at, sent);
    }
    let seen = "INSERT INTO usage_counters (container_id, rx_bytes, tx_bytes, seen_at) VALUES (?1, 1, 1, ?2)";
    for (id, at) in [("fresh", now - 60), ("gone", now - 2 * DAY)] {
        db(dir.path()).execute(seen, (id, at as f64)).unwrap();
    }

    // What the update does with the folder before this version works on it.
    drop(cashpilot_store_desktop::Store::open_with_accounts(&data).unwrap());
    ClientIdentity::load_or_init(dir.path(), None).unwrap();

    let docker = FakeDocker::new(ENGINE);
    let app = open(&docker, dir.path());
    assert_eq!(app.traffic(BUSY), (7, 5_000));
    until("the end of the old rows", || rows(dir.path()).len() == 2).await;
    let left: Vec<_> = rows(dir.path()).into_iter().map(|r| (r.1, r.3)).collect();
    assert_eq!(left, [(kept, Some(600)), (recent, Some(5_000))]);
    until("the end of the old counter", || baselines(dir.path()) == 1).await;
    assert_eq!(app.traffic(BUSY), (7, 5_000));
    let usage = app.usage(BUSY);
    let cpu = usage.cpu_percent.iter().flatten().collect::<Vec<_>>();
    assert_eq!(cpu, [&2.0]);
    app.close().await;
}
