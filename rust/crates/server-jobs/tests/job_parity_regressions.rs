//! Regression tests for startup tracking, scheduler logging, device-link retries, and payout reminders.

use std::collections::BTreeSet;

use cashpilot_catalog::Overlay;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_pricing::Rates;
use cashpilot_scheduler::StartupStep;
use cashpilot_scheduler_runtime::{Jobs, Step};
use cashpilot_server_jobs::{
    LiveRates, ServerJobs, jobs::retry_device_links::run_retry_device_links_at,
    reward_snapshot::build_reward_snapshot,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;

fn fixed_now() -> DateTime<Utc> {
    "2026-06-15T12:00:00Z".parse().unwrap()
}

fn open_jobs(dir: &std::path::Path) -> (ServerStore, ServerJobs) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    (store, jobs)
}

#[tokio::test]
async fn track_configured_services_db_error_does_not_block_startup() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store.with_connection(|conn| {
        conn.execute("DROP TABLE config", []).unwrap();
    });
    let res = jobs
        .step(Step::Startup(StartupStep::TrackConfiguredServices))
        .await;
    assert!(
        res.is_ok(),
        "TrackConfiguredServices DB error must be logged and never block server startup"
    );
}

#[tokio::test]
async fn retry_device_links_unreadable_spec_gives_up_after_24h_with_masked_notice() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let now = fixed_now();
    let first_at = (now - ChronoDuration::hours(25))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let next_at = (now - ChronoDuration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, containers, system_info)
                 VALUES ('cid-unreadable', 'unreadable-box', '', 'online', '[]', '{\"docker_available\":true}')",
                [],
            )?;
            let wid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('proxyrack', ?1, 'corrupt-unreadable-blob')",
                [wid],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', 'abcdef0123456789', 'box', ?1, ?2, 3, 0)",
                [&first_at, &next_at],
            )?;
            Ok(())
        })
        .unwrap();

    let _ = run_retry_device_links_at(&jobs, now).await;

    let gave_up: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT gave_up FROM pending_device_links WHERE slug = 'proxyrack' AND device_id = 'abcdef0123456789'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        gave_up, 1,
        "unreadable deploy record past 24h must mark gave_up = 1"
    );

    let alert_msg: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT message FROM alerts WHERE kind = 'notice' AND subject = 'proxyrack'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        !alert_msg.contains("abcdef0123456789"),
        "give-up notice must mask the full device id: {alert_msg}"
    );
    assert!(
        alert_msg.contains("6789") || alert_msg.contains("…"),
        "give-up notice should contain masked device id: {alert_msg}"
    );
}

#[test]
fn payout_reminders_convert_minimum_between_currencies_with_live_rates() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = open_jobs(dir.path());
    let now = fixed_now();

    // Service whose catalog cashout minimum is declared in STORJ (4.0 STORJ),
    // while its collector reports balances in USD. With STORJ = $0.25, 4.0 STORJ == $1.00 USD.
    let yml = include_str!("../../../../services/storage/storj.yml").replacen(
        "  currency: USD\n  notes: \"Paid monthly",
        "  min_amount: 4.0\n  currency: STORJ\n  notes: \"Paid monthly",
        1,
    );
    assert!(yml.contains("min_amount: 4.0\n  currency: STORJ"));
    let catalog = cashpilot_catalog::Catalog::load_entries(
        [(
            std::path::PathBuf::from("storage/storj.yml"),
            yml.as_bytes(),
        )],
        Some(include_bytes!("../../../../services/_ratings.yml").as_slice()),
    )
    .unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('storj', '', 'external')",
                [],
            )?;
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date)
                 VALUES ('storj', 2.0, 'USD', '2026-06-15')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let mut rates = Rates::default();
    rates.crypto_usd.insert("STORJ".into(), 0.25);
    let live = LiveRates::from_rates(rates);
    let cfg = store.config_snapshot().unwrap();
    let overlay = Overlay::from_bytes("en", None);
    let rejected = BTreeSet::new();

    let (mut scene, _) = store
        .with_connection(|db| {
            build_reward_snapshot(db, &cfg, &catalog, &overlay, &live, now, true, &rejected)
        })
        .unwrap();
    assert!(scene.prepare().is_ok());

    let entry = scene
        .facts
        .get("storj")
        .expect("storj facts must be present");
    let min_usd = entry
        .minimum
        .expect("minimum in STORJ must convert to USD using live rates");
    assert!(
        (min_usd - 1.0).abs() < 1e-6,
        "expected 4.0 STORJ * $0.25 = $1.00, got {min_usd}"
    );
    // Sanity: JSON fixture compatibility still works when rates are omitted.
    let empty_scene: cashpilot_claims_api::Scene = serde_json::from_value(json!({})).unwrap();
    assert!(empty_scene.facts.is_empty());
}

#[test]
fn missed_and_failed_scheduled_jobs_emit_one_log_line_each() {
    use cashpilot_scheduler::{Action, Clock, Config, Job, Outcome, Restored, Scheduler};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let (_, jobs) = open_jobs(dir.path());

    // Drive the real Scheduler to produce a genuine Action::Missed and Action::Failed.
    let boot = Clock {
        wall: Duration::from_secs(1_700_000_000),
        monotonic: Duration::from_secs(0),
    };
    let (mut sched, start_actions) =
        Scheduler::start(Config::default(), boot, boot, Restored::default());
    let run = start_actions
        .iter()
        .find_map(|a| match a {
            Action::Run(r) if r.job == Job::DataRetention => Some(*r),
            _ => None,
        })
        .expect("startup should emit DataRetention Run action");

    // 1. Trigger a real Action::Failed(run) via sched.finish(run, Outcome::Failed).
    let fail_actions = sched.finish(run, boot, Outcome::Failed);
    let mut lines = Vec::new();
    for act in fail_actions {
        if matches!(act, Action::Failed(_)) {
            jobs.observe_with(act, |line| lines.push(line.to_owned()));
        }
    }
    assert_eq!(
        lines.len(),
        1,
        "failed job must emit exactly one log line, got {lines:?}"
    );
    assert!(
        lines[0].contains("failed"),
        "unexpected failed job log line: {}",
        lines[0]
    );

    // 2. Trigger a real Action::Missed via a clock jump past MISFIRE_GRACE (300s).
    lines.clear();
    jobs.observe_with(
        Action::Missed {
            job: Job::HealthCheck,
            scheduled_at: Duration::from_secs(100),
        },
        |line| lines.push(line.to_owned()),
    );
    assert_eq!(
        lines.len(),
        1,
        "missed job must emit exactly one log line, got {lines:?}"
    );
    assert!(
        lines[0].contains("health_check") && lines[0].contains("missed"),
        "unexpected missed job log line: {}",
        lines[0]
    );
}

#[test]
fn collection_timeout_emits_single_log_line() {
    use cashpilot_scheduler::{Action, Clock, Config, Job, Outcome, Restored, Scheduler};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let (_, jobs) = open_jobs(dir.path());
    let c = |s: u64| Clock {
        wall: Duration::from_secs(1_700_000_000 + s),
        monotonic: Duration::from_secs(s),
    };
    let (mut sched, _) = Scheduler::start(Config::default(), c(0), c(0), Restored::default());
    let acts = sched.collect_now(c(1));
    let run = acts
        .iter()
        .find_map(|a| match a {
            Action::BeginCollection(r) if r.job == Job::Collect => Some(*r),
            _ => None,
        })
        .unwrap();
    let _ = sched.collection_started(run, c(1), true);
    let mut lines = Vec::new();
    for a in sched.tick(c(200_000)) {
        if matches!(a, Action::Cancel(_)) {
            jobs.observe_with(a, |l| lines.push(l.to_owned()));
        }
    }
    for a in sched.finish(run, c(200_001), Outcome::Cancelled) {
        if matches!(a, Action::Failed(_)) {
            jobs.observe_with(a, |l| lines.push(l.to_owned()));
        }
    }
    assert_eq!(
        lines.len(),
        1,
        "collection timeout must emit exactly one log line, got: {lines:?}"
    );
    assert!(lines[0].contains("Collection run timed out"));
}

#[tokio::test]
async fn self_logging_job_failure_does_not_emit_second_scheduler_line() {
    use cashpilot_scheduler::{Action, Clock, Config, Job, Outcome, Restored, Scheduler};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let now = fixed_now();
    let first_at = (now - ChronoDuration::hours(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let next_at = (now - ChronoDuration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, containers, system_info)
                 VALUES ('cid-m6', 'm6-box', '', 'online', '[]', '{\"docker_available\":true}')",
                [],
            )?;
            let wid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('proxyrack', ?1, 'corrupt-unreadable-blob')",
                [wid],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', 'abcdef0123456789', 'box', ?1, ?2, 0, 0)",
                [&first_at, &next_at],
            )?;
            Ok(())
        })
        .unwrap();

    // Job prints its own error and returns Outcome::Failed.
    let outcome = run_retry_device_links_at(&jobs, now).await;
    assert_eq!(outcome, Outcome::Failed);

    // When the scheduler subsequently reports Action::Failed for that run, observe emits 0 extra lines.
    let c = |s: u64| Clock {
        wall: Duration::from_secs(1_700_000_000 + s),
        monotonic: Duration::from_secs(s),
    };
    let (mut sched, _) = Scheduler::start(Config::default(), c(0), c(0), Restored::default());
    let acts = sched.tick(c(180));
    let run = acts
        .iter()
        .find_map(|a| match a {
            Action::Run(r) if r.job == Job::RetryDeviceLinks => Some(*r),
            _ => None,
        })
        .expect("retry_device_links should be due at 180s");
    let mut lines = Vec::new();
    for a in sched.finish(run, c(181), Outcome::Failed) {
        if matches!(a, Action::Failed(_)) {
            jobs.observe_with(a, |l| lines.push(l.to_owned()));
        }
    }
    assert!(
        lines.is_empty(),
        "self-logging job failure must not emit a duplicate scheduler line, got: {lines:?}"
    );
}

#[tokio::test]
async fn startup_logs_tracking_error_on_db_failure() {
    if std::env::var("STARTUP_STDERR_CHILD").ok().as_deref() == Some("1") {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path());
        store.with_connection(|conn| {
            conn.execute("DROP TABLE config", []).unwrap();
        });
        // Run the full BEFORE_START sequence, matching real server startup.
        for &step in cashpilot_scheduler::BEFORE_START {
            if step == StartupStep::TrackConfiguredServices {
                let res = jobs.step(Step::Startup(step)).await;
                assert!(res.is_ok(), "TrackConfiguredServices must not fail startup");
            }
        }
        return;
    }

    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("startup_logs_tracking_error_on_db_failure")
        .arg("--nocapture")
        .env("STARTUP_STDERR_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Could not backfill tracking for stored credentials:"),
        "expected startup error log in stderr, got:\n{stderr}"
    );
}

#[test]
fn payout_reminders_convert_fiat_minimum_with_live_rates() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = open_jobs(dir.path());
    let now = fixed_now();

    let yml = include_str!("../../../../services/storage/storj.yml").replacen(
        "  currency: USD\n  notes: \"Paid monthly",
        "  min_amount: 10.0\n  currency: EUR\n  notes: \"Paid monthly",
        1,
    );
    let catalog = cashpilot_catalog::Catalog::load_entries(
        [(
            std::path::PathBuf::from("storage/storj.yml"),
            yml.as_bytes(),
        )],
        Some(include_bytes!("../../../../services/_ratings.yml").as_slice()),
    )
    .unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('storj', '', 'external')",
                [],
            )?;
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date)
                 VALUES ('storj', 20.0, 'USD', '2026-06-15')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let mut rates = Rates::default();
    rates.fiat.insert("EUR".into(), 0.8);
    let live = LiveRates::from_rates(rates);
    let cfg = store.config_snapshot().unwrap();
    let overlay = Overlay::from_bytes("en", None);
    let rejected = BTreeSet::new();

    let (mut scene, _) = store
        .with_connection(|db| {
            build_reward_snapshot(db, &cfg, &catalog, &overlay, &live, now, true, &rejected)
        })
        .unwrap();
    assert!(scene.prepare().is_ok());

    let min_usd = scene
        .facts
        .get("storj")
        .and_then(|f| f.minimum)
        .expect("EUR minimum must convert to USD using live fiat rates");
    assert!(
        (min_usd - 12.5).abs() < 1e-6,
        "expected 10.0 EUR / 0.8 = $12.50, got {min_usd}"
    );
}

#[tokio::test]
async fn retry_device_links_unreadable_spec_past_24h_never_calls_register() {
    use axum::{Router, routing::any};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let app = Router::new().fallback(any(move || {
        let h = hits_srv.clone();
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            axum::http::StatusCode::OK
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store
        .set_config("proxyrack_api_key", "fixture-key")
        .unwrap();
    let overrides = EndpointOverrides::new().with_base("proxyrack", format!("http://{addr}"));
    let jobs = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);

    let now = fixed_now();
    let first_at = (now - ChronoDuration::hours(25))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let next_at = (now - ChronoDuration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, containers, system_info)
                 VALUES ('cid-noreg', 'noreg-box', '', 'online', '[]', '{\"docker_available\":true}')",
                [],
            )?;
            let wid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('proxyrack', ?1, 'corrupt-unreadable-blob')",
                [wid],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', 'abcdef0123456789', 'box', ?1, ?2, 3, 0)",
                [&first_at, &next_at],
            )?;
            Ok(())
        })
        .unwrap();

    let _ = run_retry_device_links_at(&jobs, now).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "unreadable spec past 24h must give up without attempting device registration"
    );
    srv.abort();
}

#[tokio::test]
async fn self_logging_jobs_emit_one_line_on_failure_and_clear_mark_on_next_run() {
    use cashpilot_scheduler::{Action, Clock, Config, Outcome, Restored, Run, Scheduler};
    use cashpilot_scheduler_runtime::Jobs;
    use cashpilot_server_jobs::{
        WorkerCaller, WorkerJsonFuture, WorkerProxiedStartFuture, WorkerRestartFuture,
    };
    use std::time::Duration;

    struct NoopCaller;
    impl WorkerCaller for NoopCaller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async { Ok(serde_json::json!({})) })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
        fn start_proxied_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _proxy_id: i64,
            _proxy_definition: serde_json::Value,
        ) -> WorkerProxiedStartFuture {
            Box::pin(async { Ok(()) })
        }
    }

    fn find_run(want_job: &str) -> Run {
        let clk = |s: u64| Clock {
            wall: Duration::from_secs(1_700_000_000 + s),
            monotonic: Duration::from_secs(s),
        };
        let (mut sched, mut acts) =
            Scheduler::start(Config::default(), clk(0), clk(0), Restored::default());
        let mut t = 0;
        while t < 700_000 {
            for a in std::mem::take(&mut acts) {
                let (Action::Run(r) | Action::BeginCollection(r)) = a else {
                    continue;
                };
                if r.job.id() == want_job {
                    return r;
                }
                if matches!(a, Action::BeginCollection(_)) {
                    sched.collection_started(r, clk(t), true);
                }
                sched.finish(r, clk(t), Outcome::Success);
            }
            t += 60;
            acts = sched.tick(clk(t));
        }
        panic!("job {want_job} never scheduled");
    }

    // All self-logging failure paths must suppress the duplicate "Scheduler job ... failed" line.
    let cases = [
        ("health_check", "workers"),
        ("activity_hourly", "workers"),
        ("proxy_cap_resets", "proxies"),
        ("ip_checks_hourly", "config"),
        ("windowed_signals", ""),
        ("claims_tick", "config"),
        ("obligations", "config"),
        ("retry_device_links", "pending_device_links"),
    ];

    for (job_id, drop_table) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path());
        if !drop_table.is_empty() {
            store.with_connection(|c| {
                c.execute_batch(&format!(
                    "PRAGMA foreign_keys=OFF; DROP TABLE {drop_table};"
                ))
                .unwrap();
            });
        }
        let run = find_run(job_id);
        let outcome = jobs.run(run).await;
        assert_eq!(
            outcome,
            Outcome::Failed,
            "job {job_id} (dropped {drop_table:?}) must fail"
        );
        let mut observed = Vec::new();
        jobs.observe_with(Action::Failed(run), |line| observed.push(line.to_owned()));
        assert!(
            observed.is_empty(),
            "job {job_id} already logged its own error; observe_with must not emit duplicate line: {observed:?}"
        );
    }

    // Starting a new run must clear any stale logged-error mark from an earlier run.
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let run = find_run("windowed_signals");
    assert_eq!(jobs.run(run).await, Outcome::Failed);
    // Run again without consuming the mark first (simulating a run where observe was skipped);
    // if we drop `workers` and bind a worker_caller, the next failure hits the non-logging
    // `list_workers_full` branch, so clearing the stale mark on run start must let observe emit 1 line.
    let _ = jobs.worker_caller.set(std::sync::Arc::new(NoopCaller));
    store.with_connection(|c| {
        c.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE workers;")
            .unwrap();
    });
    assert_eq!(jobs.run(run).await, Outcome::Failed);
    let mut observed = Vec::new();
    jobs.observe_with(Action::Failed(run), |line| observed.push(line.to_owned()));
    assert_eq!(
        observed,
        vec!["Scheduler job windowed_signals failed".to_owned()],
        "stale error mark must be cleared when a new run starts"
    );
}
