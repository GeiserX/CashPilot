//! A stop made from the dashboard keeps the "not running" alert quiet for that copy on that
//! box, and for nothing else.

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{ServerJobs, jobs::health_check::run_health_check_at};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};

const SLUG: &str = "honeygain";

struct Fleet {
    _dir: tempfile::TempDir,
    store: ServerStore,
    jobs: ServerJobs,
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap()
}

fn ago(minutes: i64) -> String {
    (now() - Duration::minutes(minutes)).to_rfc3339()
}

/// Copy `instance` of the service, exited three hours ago.
fn down(instance: impl Into<Value>) -> Value {
    json!({"slug": SLUG, "name": "cashpilot-honeygain", "status": "exited", "deployed_by": "worker",
           "instance": instance.into(), "finished_at": ago(180), "exit_code": 0})
}

/// The same copy under the container name a second copy has.
fn second(mut row: Value) -> Value {
    row["name"] = json!("cashpilot-honeygain-2");
    row
}

fn running() -> Value {
    json!({"slug": SLUG, "name": "cashpilot-honeygain", "status": "running",
           "deployed_by": "worker", "instance": 1})
}

impl Fleet {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
        let settings = ServerSettings::read(&env).into_result().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let jobs = ServerJobs::new(
            store.clone(),
            settings,
            HttpClient::default(),
            EndpointOverrides::new(),
        );
        Self {
            _dir: dir,
            store,
            jobs,
        }
    }

    fn add_box(&self, name: &str, containers: Value) -> i64 {
        let info = json!({"docker_available": true, "containers_listed": true});
        self.store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
                     VALUES (?1, '', ?1, 'online', '2026-06-15 12:00:00', ?2, '[]', ?3)",
                    params![name, containers.to_string(), info.to_string()],
                )?;
                Ok::<i64, rusqlite::Error>(c.last_insert_rowid())
            })
            .unwrap()
    }

    fn reports(&self, worker: i64, containers: Value) {
        self.store
            .with_connection(|c| {
                c.execute(
                    "UPDATE workers SET containers = ?1 WHERE id = ?2",
                    params![containers.to_string(), worker],
                )
            })
            .unwrap();
    }

    fn did(&self, event: &str, worker: Option<i64>, copy: Option<i64>) {
        self.store
            .record_health_event(SLUG, event, "", worker, copy)
            .unwrap();
    }

    /// One health check; the text of the alert it leaves, if any.
    async fn alert(&self) -> Option<String> {
        self.alert_after(0).await
    }

    /// The same, with this many minutes gone by.
    async fn alert_after(&self, minutes: i64) -> Option<String> {
        let at = now() + Duration::minutes(minutes);
        assert_eq!(run_health_check_at(&self.jobs, at).await, Outcome::Success);
        let mut rows = self.store.list_alerts_by_kind("container", 10).unwrap();
        assert!(rows.len() <= 1, "one alert per service: {rows:?}");
        rows.pop().map(|a| {
            assert_eq!(a.subject, SLUG);
            a.message
        })
    }
}

#[tokio::test]
async fn a_start_on_another_box_does_not_rearm_a_stopped_copy() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1)]));
    let bravo = fleet.add_box("bravo", json!([running()]));
    fleet.did("stop", Some(alpha), Some(1));
    fleet.did("start", Some(bravo), Some(1));
    assert_eq!(fleet.alert().await, None);
}

#[tokio::test]
async fn a_copy_stopped_elsewhere_still_alerts_beside_one_stopped_here() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1)]));
    let bravo = fleet.add_box("bravo", json!([down(1)]));
    fleet.did("stop", Some(alpha), Some(1));
    fleet.did("start", Some(bravo), Some(1));
    let message = fleet.alert().await.expect("nobody stopped it on bravo");
    assert!(message.contains("bravo"), "{message}");
    assert!(!message.contains("alpha"), "{message}");
}

#[tokio::test]
async fn a_removal_is_quiet_for_every_copy_and_no_action_is_not() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1), second(down(2))]));
    let message = fleet
        .alert()
        .await
        .expect("a docker stop is no dashboard stop");
    assert!(
        message
            .ends_with("stop it from the dashboard too: a stop made there keeps this alert quiet."),
        "{message}"
    );
    fleet.did("remove", Some(alpha), None);
    assert_eq!(fleet.alert().await, None);
}

#[tokio::test]
async fn a_stop_of_copy_one_does_not_hide_a_crash_of_copy_two() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1), second(down(2))]));
    fleet.did("stop", Some(alpha), Some(1));
    assert!(fleet.alert().await.is_some(), "copy 2 crashed");

    fleet.did("stop", Some(alpha), Some(2));
    assert_eq!(fleet.alert().await, None, "both copies were stopped here");
}

#[tokio::test]
async fn a_copy_number_that_cannot_be_read_does_not_hide_behind_copy_one() {
    for instance in [json!("junk"), json!(1.5)] {
        let fleet = Fleet::new();
        let alpha = fleet.add_box("alpha", json!([down(instance.clone())]));
        fleet.did("stop", Some(alpha), Some(1));
        assert!(fleet.alert().await.is_some(), "copy {instance}");
    }
}

#[tokio::test]
async fn a_stop_clears_an_alert_that_is_already_raised() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1)]));
    assert!(fleet.alert().await.is_some());
    fleet.did("stop", Some(alpha), Some(1));
    assert_eq!(fleet.alert().await, None);
}

#[tokio::test]
async fn running_again_or_leaving_the_box_clears_the_alert() {
    for after in [json!([running()]), json!([])] {
        let fleet = Fleet::new();
        let alpha = fleet.add_box("alpha", json!([down(1)]));
        assert!(fleet.alert().await.is_some());
        fleet.reports(alpha, after.clone());
        assert_eq!(fleet.alert().await, None, "{after}");
    }
}

#[tokio::test]
async fn a_copy_nobody_stopped_keeps_the_alert_even_inside_its_grace_time() {
    let fleet = Fleet::new();
    let alpha = fleet.add_box("alpha", json!([down(1)]));
    let raised = fleet.alert().await.expect("down for three hours");
    fleet.did("stop", Some(alpha), Some(1));
    let mut fresh = down(1);
    fresh["finished_at"] = json!(ago(5));
    fleet.add_box("bravo", json!([fresh]));
    assert_eq!(fleet.alert().await, Some(raised));
}

#[tokio::test]
async fn a_stop_recorded_before_boxes_were_counts_for_every_box() {
    let fleet = Fleet::new();
    fleet.add_box("alpha", json!([down(1)]));
    let bravo = fleet.add_box("bravo", json!([down(1)]));
    fleet.did("stop", None, None);
    assert_eq!(fleet.alert().await, None);

    fleet.did("start", Some(bravo), Some(1));
    let message = fleet.alert().await.expect("started on bravo since");
    assert!(!message.contains("alpha"), "{message}");
}

#[tokio::test]
async fn a_node_waiting_for_the_fence_says_the_same_about_a_dashboard_stop() {
    let fleet = Fleet::new();
    let mut node = down(1);
    node["slug"] = json!("mysterium");
    node["name"] = json!("cashpilot-mysterium");
    fleet.add_box("alpha", json!([node]));
    assert_eq!(
        run_health_check_at(&fleet.jobs, now()).await,
        Outcome::Success
    );
    let rows = fleet.store.list_alerts_by_kind("container", 10).unwrap();
    assert!(
        rows[0]
            .message
            .contains("stop it from the dashboard, which keeps this alert quiet"),
        "{rows:?}"
    );
}

/// Docker never starts such a container again, so the owner is told why it stays down.
#[tokio::test]
async fn a_container_that_docker_will_not_restart_is_named_as_such() {
    for (policy, named) in [("no", true), ("unless-stopped", false), ("always", false)] {
        let fleet = Fleet::new();
        let mut row = down(1);
        row["restart_policy"] = json!(policy);
        fleet.add_box("alpha", json!([row]));
        let message = fleet.alert().await.expect("down for three hours");
        assert_eq!(
            message.contains("restart policy is \"no\""),
            named,
            "{policy}: {message}"
        );
        assert_eq!(message.contains("restart policy"), named, "{message}");
    }
}

/// An old worker does not say when a container stopped, so the time runs from the first check.
#[tokio::test]
async fn without_a_stop_time_the_half_hour_starts_at_the_first_check() {
    let fleet = Fleet::new();
    let mut row = down(1);
    row.as_object_mut().unwrap().remove("finished_at");
    fleet.add_box("alpha", json!([row]));
    for (minutes, alerts) in [(0, false), (29, false), (30, true)] {
        let found = fleet.alert_after(minutes).await;
        assert_eq!(found.is_some(), alerts, "{minutes}: {found:?}");
    }
}

#[tokio::test]
async fn a_container_of_someone_else_or_an_app_on_a_phone_is_no_alert() {
    let fleet = Fleet::new();
    let mut foreign = down(1);
    foreign["deployed_by"] = json!("external");
    fleet.add_box("alpha", json!([foreign]));
    let phone = fleet.add_box("pixel", json!([down(1)]));
    fleet
        .store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info = '{\"os\":\"Android\"}' WHERE id = ?1",
                [phone],
            )
        })
        .unwrap();
    assert_eq!(fleet.alert().await, None);
}
