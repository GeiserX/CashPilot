//! The alert for a proxied copy, or the tunnel it lives in, that is gone, down or stuck.

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{ServerJobs, jobs::health_check::run_health_check_at};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap()
}

/// One box named alpha and the proxy "home socks" (number 3).
struct Fleet {
    _dir: tempfile::TempDir,
    store: ServerStore,
    jobs: ServerJobs,
    alpha: i64,
}

/// What the worker says about the copy of `slug` through proxy 3.
fn copy(slug: &str, status: &str, tunnel: &str, held: Value) -> Value {
    json!({"slug": slug, "proxy_id": 3, "name": format!("cashpilot-{slug}-p3"), "status": status,
           "tunnel_status": tunnel, "tunnel_shared": true, "held": held})
}

fn running(slug: &str) -> Value {
    copy(slug, "running", "running", json!(false))
}

/// A copy in the new tunnel of a change that the worker could not finish.
fn stuck(slug: &str, reason: &str) -> Value {
    let mut entry = copy(slug, "running", "missing", json!(false));
    entry["tunnel_shared"] = json!(false);
    entry["tunnel_change"] =
        json!({"tunnel": "cashpilot-tunnel-p3-next", "age_seconds": 7200, "reason": reason});
    entry
}

impl Fleet {
    /// Each service is deployed on alpha and has a copy there that is hours old.
    fn new(services: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
        let settings = ServerSettings::read(&env).into_result().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let definition = store
            .fernet()
            .encrypt_value(&json!({"name": "home socks"}).to_string())
            .unwrap();
        let alpha = store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO proxies (id, definition_encrypted, state) VALUES (3, ?1, '{}')",
                    [&definition],
                )?;
                c.execute(
                    "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
                     VALUES ('alpha', '', 'alpha', 'online', '2026-06-15 12:00:00', '[]', '[]', '{}')",
                    [],
                )?;
                let alpha = c.last_insert_rowid();
                for slug in services {
                    c.execute(
                        "INSERT INTO proxied_copies (proxy_id, worker_id, slug, created_at)
                         VALUES (3, ?1, ?2, '2026-06-15 06:00:00')",
                        params![alpha, slug],
                    )?;
                    c.execute(
                        "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                         VALUES (?1, ?2, '', '2026-06-15 06:00:00')",
                        params![slug, alpha],
                    )?;
                }
                Ok::<i64, rusqlite::Error>(alpha)
            })
            .unwrap();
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
            alpha,
        }
    }

    fn sql(&self, statement: &str) {
        self.store
            .with_connection(|c| c.execute_batch(statement))
            .unwrap();
    }

    /// The box reports these copies, and nothing else.
    fn reports(&self, copies: Value) {
        self.says(json!({"docker_available": true, "containers_listed": true,
                         "features": ["proxy_tunnel"], "proxied": copies}));
    }

    fn says(&self, info: Value) {
        self.store
            .with_connection(|c| {
                c.execute(
                    "UPDATE workers SET system_info = ?1 WHERE id = ?2",
                    params![info.to_string(), self.alpha],
                )
            })
            .unwrap();
    }

    /// The subjects and texts after one health check, `minutes` after the first.
    async fn alerts(&self, minutes: i64) -> Vec<(String, String)> {
        let at = now() + Duration::minutes(minutes);
        assert_eq!(run_health_check_at(&self.jobs, at).await, Outcome::Success);
        let rows = self.store.list_alerts_by_kind("proxied", 10).unwrap();
        rows.into_iter().map(|a| (a.subject, a.message)).collect()
    }

    /// First sight, then the same picture once the 30 minutes of grace are over.
    async fn past_grace(&self) -> Vec<(String, String)> {
        assert!(self.alerts(0).await.is_empty(), "inside the grace time");
        self.alerts(31).await
    }

    fn subject(&self, container: &str) -> String {
        format!("{container}@{}", self.alpha)
    }

    /// The text of the only alert, which must be about `container`.
    #[track_caller]
    fn only(&self, alerts: &[(String, String)], container: &str) -> String {
        let [(subject, message)] = alerts else {
            panic!("expected one alert for {container}, got {alerts:?}");
        };
        assert_eq!(*subject, self.subject(container));
        message.clone()
    }
}

#[tokio::test]
async fn only_the_copy_that_is_gone_alerts_and_its_return_clears_it() {
    let fleet = Fleet::new(&["earnfm", "honeygain"]);
    fleet.reports(json!([running("honeygain")]));
    let message = fleet.only(&fleet.past_grace().await, "cashpilot-earnfm-p3");
    assert!(
        message.contains("no longer runs it")
            && message.contains("alpha")
            && message.contains("home socks"),
        "{message}"
    );
    fleet.reports(json!([running("honeygain"), running("earnfm")]));
    assert!(fleet.alerts(32).await.is_empty());
}

#[tokio::test]
async fn a_fresh_copy_has_its_grace_time_from_its_own_start() {
    let fleet = Fleet::new(&["earnfm"]);
    fleet.sql("UPDATE proxied_copies SET created_at = '2026-06-15 12:10:00'");
    fleet.reports(json!([]));
    assert!(fleet.past_grace().await.is_empty());
    assert_eq!(fleet.alerts(41).await.len(), 1);
}

#[tokio::test]
async fn a_crashed_copy_beside_a_running_tunnel_alerts() {
    let fleet = Fleet::new(&["earnfm"]);
    fleet.reports(json!([copy("earnfm", "exited", "running", json!(false))]));
    let message = fleet.only(&fleet.past_grace().await, "cashpilot-earnfm-p3");
    assert!(message.contains("has not been running since"), "{message}");
}

#[tokio::test]
async fn one_lost_tunnel_is_one_alert_that_names_every_copy_in_it() {
    let services = ["earnfm", "honeygain", "traffmonetizer"];
    for (status, text) in [("missing", "is gone"), ("exited", "has not been running")] {
        let fleet = Fleet::new(&services);
        let rows = services.map(|slug| copy(slug, "exited", status, json!(false)));
        fleet.reports(json!(rows));
        let message = fleet.only(&fleet.past_grace().await, "cashpilot-tunnel-p3");
        assert!(message.contains(text), "{status}: {message}");
        let named = "cashpilot-earnfm-p3, cashpilot-honeygain-p3, cashpilot-traffmonetizer-p3";
        assert!(message.contains(named), "{message}");
    }
}

#[tokio::test]
async fn a_tunnel_of_one_copy_is_named_after_it() {
    let fleet = Fleet::new(&["earnfm"]);
    let mut entry = copy("earnfm", "exited", "exited", json!(false));
    entry["tunnel_shared"] = json!(false);
    fleet.reports(json!([entry]));
    fleet.only(&fleet.past_grace().await, "cashpilot-tunnel-earnfm-p3");
}

#[tokio::test]
async fn a_skipped_recovery_says_the_reason_of_the_worker() {
    let fleet = Fleet::new(&["earnfm"]);
    let mut entry = copy("earnfm", "exited", "exited", json!(false));
    entry["recovery_skipped"] = json!("The tunnel image could not be pulled.");
    fleet.reports(json!([entry]));
    let message = fleet.only(&fleet.past_grace().await, "cashpilot-earnfm-p3");
    assert!(
        message.ends_with("on alpha. The tunnel image could not be pulled."),
        "{message}"
    );
}

#[tokio::test]
async fn a_stuck_tunnel_change_says_its_age_and_reason_and_not_that_it_is_gone() {
    let fleet = Fleet::new(&["earnfm", "honeygain", "traffmonetizer"]);
    let why = "its probe timed out";
    fleet.reports(json!([
        stuck("honeygain", why),
        stuck("earnfm", why),
        running("traffmonetizer")
    ]));
    let message = fleet.only(&fleet.past_grace().await, "cashpilot-tunnel-p3-next");
    for part in [
        "2 h 0 min ago",
        "Reason: its probe timed out. The copies",
        "(cashpilot-earnfm-p3, cashpilot-honeygain-p3)",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(!message.contains("is gone"), "{message}");

    // A box that cannot be seen keeps the alert; the finished change clears it.
    fleet.sql("UPDATE workers SET status = 'offline'");
    assert_eq!(fleet.alerts(40).await.len(), 1);
    fleet.sql("UPDATE workers SET status = 'online'");
    fleet.reports(json!([
        running("honeygain"),
        running("earnfm"),
        running("traffmonetizer")
    ]));
    assert!(fleet.alerts(41).await.is_empty());
}

#[tokio::test]
async fn a_stuck_change_ends_its_reason_with_one_full_stop() {
    for (reason, said) in [
        (
            "its probe timed out.",
            "Reason: its probe timed out. The copies",
        ),
        ("", "Reason: the worker did not say why. The copies"),
    ] {
        let fleet = Fleet::new(&["earnfm"]);
        fleet.reports(json!([stuck("earnfm", reason)]));
        let message = fleet.only(&fleet.past_grace().await, "cashpilot-tunnel-p3-next");
        assert!(message.contains(said), "{message}");
    }
}

#[tokio::test]
async fn an_older_worker_that_reports_no_change_keeps_the_gone_alert() {
    let fleet = Fleet::new(&["earnfm"]);
    let mut entry = stuck("earnfm", "");
    entry.as_object_mut().unwrap().remove("tunnel_change");
    fleet.reports(json!([entry]));
    let message = fleet.only(&fleet.past_grace().await, "cashpilot-tunnel-p3");
    assert!(message.contains("is gone"), "{message}");
}

#[tokio::test]
async fn what_cashpilot_or_the_owner_did_on_purpose_is_quiet() {
    for done in [
        "UPDATE proxied_copies SET removing_since = '2026-06-15 10:00:00'",
        "UPDATE proxied_copies SET stopped_by_cap = 1",
        "UPDATE proxies SET state = '{\"capped_at\":\"2026-06-15T10:00:00\"}'",
        "DELETE FROM deployment_specs",
    ] {
        let fleet = Fleet::new(&["earnfm"]);
        fleet.sql(done);
        fleet.reports(json!([]));
        assert!(fleet.past_grace().await.is_empty(), "{done}");
    }
    let fleet = Fleet::new(&["earnfm"]);
    fleet.reports(json!([copy("earnfm", "exited", "exited", json!(true))]));
    assert!(fleet.past_grace().await.is_empty(), "the owner stopped it");
}

#[tokio::test]
async fn an_older_worker_that_does_not_say_held_alerts_only_on_what_is_gone() {
    let fleet = Fleet::new(&["earnfm", "honeygain"]);
    fleet.reports(json!([copy("earnfm", "exited", "exited", Value::Null)]));
    fleet.only(&fleet.past_grace().await, "cashpilot-honeygain-p3");
}

#[tokio::test]
async fn a_service_without_a_deployment_record_alerts_while_the_box_runs_it() {
    let fleet = Fleet::new(&["earnfm"]);
    fleet.sql("DELETE FROM deployment_specs");
    fleet.sql(
        r#"UPDATE workers SET containers =
           '[{"slug":"earnfm","name":"cashpilot-earnfm","status":"running","deployed_by":"worker"}]'"#,
    );
    fleet.reports(json!([]));
    fleet.only(&fleet.past_grace().await, "cashpilot-earnfm-p3");

    // A box without Docker lists nothing, which does not mean that the service was removed.
    fleet.sql("UPDATE workers SET containers = '[]'");
    fleet.says(json!({"docker_available": false, "features": ["proxy_tunnel"], "proxied": []}));
    assert_eq!(fleet.alerts(32).await.len(), 1);
    fleet.reports(json!([]));
    assert!(fleet.alerts(33).await.is_empty(), "now it was");
}

#[tokio::test]
async fn a_box_that_cannot_tell_raises_nothing_and_keeps_what_is_raised() {
    let info = |docker: bool, features: Value, proxied: Value| {
        json!({"docker_available": docker, "containers_listed": true,
               "features": features, "proxied": proxied})
    };
    let tunnels = json!(["proxy_tunnel"]);
    for (what, answer) in [
        ("offline", None),
        ("no Docker", Some(info(false, tunnels.clone(), json!([])))),
        ("too old", Some(info(true, json!(["instances"]), json!([])))),
        ("read failed", Some(info(true, tunnels, Value::Null))),
    ] {
        let fleet = Fleet::new(&["earnfm"]);
        fleet.reports(json!([]));
        let blind = || match &answer {
            Some(info) => fleet.says(info.clone()),
            None => fleet.sql("UPDATE workers SET status = 'offline'"),
        };
        blind();
        assert!(fleet.past_grace().await.is_empty(), "{what}");

        fleet.sql("UPDATE workers SET status = 'online'");
        fleet.reports(json!([]));
        fleet.alerts(40).await;
        assert_eq!(fleet.alerts(75).await.len(), 1, "{what}: seen again");
        blind();
        assert_eq!(fleet.alerts(80).await.len(), 1, "{what}: kept");
    }
}

#[tokio::test]
async fn a_start_that_needs_approval_after_a_cap_alerts_until_it_is_decided() {
    let fleet = Fleet::new(&["earnfm"]);
    fleet.sql("UPDATE proxied_copies SET stopped_by_cap = 1");
    fleet.reports(json!([copy("earnfm", "exited", "exited", json!(true))]));
    let health = &fleet.jobs.fleet;
    health.record_proxy_start_needs_approval(3, fleet.alpha, "earnfm");

    // While the cap still holds the copy there is nothing to approve.
    fleet.sql("UPDATE proxies SET state = '{\"capped_at\":\"2026-06-15T10:00:00\"}'");
    assert!(fleet.past_grace().await.is_empty());
    fleet.sql("UPDATE proxies SET state = '{}'");

    assert!(fleet.alerts(40).await.is_empty());
    let message = fleet.only(&fleet.alerts(75).await, "cashpilot-earnfm-p3");
    assert!(message.contains("Press Start for this copy"), "{message}");

    health.clear_proxy_start_needs_approval(3, fleet.alpha, "earnfm");
    assert!(fleet.alerts(76).await.is_empty());
}
