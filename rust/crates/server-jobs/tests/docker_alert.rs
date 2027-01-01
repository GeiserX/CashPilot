//! The alert for a worker that answers but has lost Docker: what the owner must do on that
//! machine, and since when.

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{ServerJobs, jobs::health_check::run_health_check_at};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};

struct Fleet {
    dir: tempfile::TempDir,
    store: ServerStore,
    jobs: ServerJobs,
}

/// 12:00 plus `minutes`.
fn at(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap() + chrono::Duration::minutes(minutes)
}

fn jobs_on(dir: &std::path::Path, store: &ServerStore) -> ServerJobs {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    )
}

impl Fleet {
    /// One box without Docker, whose last heartbeat came at 12:00.
    fn new(info: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
                     VALUES ('ct', '', 'cid-ct', 'online', '2026-06-15 12:00:00', '[]', '[]', '{}')",
                    [],
                )
            })
            .unwrap();
        let jobs = jobs_on(dir.path(), &store);
        let fleet = Self { dir, store, jobs };
        fleet.reports(info);
        fleet
    }

    fn reports(&self, mut info: Value) {
        info["docker_available"] = json!(false);
        self.store
            .with_connection(|c| {
                c.execute("UPDATE workers SET system_info = ?1", [info.to_string()])
            })
            .unwrap();
    }

    fn restart_server(&mut self) {
        self.jobs = jobs_on(self.dir.path(), &self.store);
    }

    /// One health check; the alert it leaves.
    async fn alert(&self, minutes: i64) -> Option<String> {
        assert_eq!(
            run_health_check_at(&self.jobs, at(minutes)).await,
            Outcome::Success
        );
        let mut rows = self.store.list_alerts_by_kind("docker", 10).unwrap();
        assert!(rows.len() <= 1, "{rows:?}");
        rows.pop().map(|a| a.message)
    }
}

#[tokio::test]
async fn the_fix_is_the_one_for_how_that_worker_reaches_docker() {
    let proxy = "Fix: on that machine, run docker restart cashpilot-socket-proxy. ";
    let socket =
        "Fix: on that machine, restart the worker container. It holds the Docker socket itself. ";
    let either = "Fix: on that machine, run docker restart cashpilot-socket-proxy, or restart the worker if it has no proxy. ";
    for (access, fix, cause) in [
        (json!("proxy"), proxy, true),
        (json!("proxy_and_socket"), proxy, true),
        (json!("socket"), socket, false),
        // A worker that does not say, and one that says something newer.
        (Value::Null, either, true),
        (json!("another"), either, true),
    ] {
        let fleet = Fleet::new(json!({"docker_access": access, "docker_unreachable_for": 2400}));
        let message = fleet.alert(0).await.expect("down for 40 minutes");
        assert!(message.contains("'ct'"), "{access}: {message}");
        assert!(message.contains(fix), "{access}: {message}");
        assert!(
            message.contains("faq/#worker-lost-docker"),
            "{access}: {message}"
        );
        // A worker that holds the socket itself is not told about the proxy's.
        let told = message.contains("A Docker update that replaces its socket causes this");
        assert_eq!(told, cause, "{access}: {message}");
    }
}

#[tokio::test]
async fn the_start_is_the_one_the_worker_reports() {
    let fleet = Fleet::new(json!({"docker_unreachable_for": 2400}));
    let message = fleet.alert(0).await.unwrap();
    assert!(message.contains("since 2026-06-15 11:20 UTC"), "{message}");

    // Inside the 30 minutes nobody is paged, also when an older outage was longer.
    let fleet = Fleet::new(json!({}));
    assert_eq!(fleet.alert(-60).await, None);
    fleet.reports(json!({"docker_unreachable_for": 360}));
    assert_eq!(fleet.alert(0).await, None);
}

#[tokio::test]
async fn a_server_restart_keeps_the_start_of_the_outage() {
    // A worker that does not say since when.
    let mut fleet = Fleet::new(json!({}));
    assert_eq!(fleet.alert(0).await, None);
    let message = fleet.alert(30).await.expect("30 minutes without Docker");
    assert!(message.contains("since 2026-06-15 12:00 UTC"), "{message}");

    fleet.restart_server();
    let message = fleet
        .alert(50)
        .await
        .expect("the stored alert stands at once");
    assert!(message.contains("since 2026-06-15 12:00 UTC"), "{message}");

    // A stored time that cannot be read: the alert still stands, from now on.
    fleet
        .store
        .with_connection(|c| c.execute("UPDATE alerts SET created_at = ?1", params!["no time"]))
        .unwrap();
    fleet.restart_server();
    assert!(fleet.alert(60).await.is_some());
}

#[tokio::test]
async fn a_start_that_cannot_be_true_counts_from_now() {
    for seconds in [
        json!("2400"),
        json!(-5),
        json!(true),
        json!(1e30),
        json!(i64::MAX),
        Value::Null,
    ] {
        let fleet = Fleet::new(json!({"docker_unreachable_for": seconds}));
        assert_eq!(fleet.alert(0).await, None, "{seconds}");
        let message = fleet.alert(30).await.expect("30 minutes later");
        assert!(
            message.contains("since 2026-06-15 12:00 UTC"),
            "{seconds}: {message}"
        );
    }
}
