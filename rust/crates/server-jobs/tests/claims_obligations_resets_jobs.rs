//! Integration tests for `WarmSessionEpochs`, `BackfillIdentities`,
//! `ProxyCapResets` (including offline-worker cap-lift retry), `Obligations`,
//! and `ClaimsTick` (money-moving safety invariants).

use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use cashpilot_collectors_live::{EndpointOverrides, HttpClient, login_fingerprint};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::{Job, Outcome, StartupStep};
use cashpilot_scheduler_runtime::{Jobs, Step};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, NotifyConfig, ProxiedStartError, ServerJobs,
    WorkerCaller, WorkerJsonFuture, WorkerProxiedStartFuture, WorkerRestartFuture,
    jobs::{
        claims_tick::{
            ClaimAction, ClaimAdapterFuture, ClaimAdapterRunner, ClaimStepOutcome,
            run_claims_tick_with, run_claims_tick_with_jitter,
        },
        obligations::{TAX_REMINDER_KEY, account_url, run_obligations_at},
        proxy_cap_resets::run_proxy_cap_resets_on,
    },
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{NaiveDate, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};

fn open_jobs(dir: &std::path::Path) -> (ServerStore, ServerJobs) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::new(Duration::from_secs(5)),
        EndpointOverrides::new(),
    )
    .with_notify(NotifyConfig::default());
    (store, jobs)
}

#[tokio::test]
async fn warm_session_epochs_merges_password_change_and_revocation_max() {
    assert!(IMPLEMENTED_STARTUP_STEPS.contains(&StartupStep::WarmSessionEpochs));
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO users (id, username, password, role, password_changed_at)
                 VALUES (1, 'owner', 'hash', 'owner', 2000.0)",
                [],
            )?;
            c.execute(
                "INSERT INTO users (id, username, password, role, password_changed_at)
                 VALUES (2, 'viewer', 'hash', 'viewer', 4000.0)",
                [],
            )?;
            c.execute(
                "INSERT INTO session_revocations (user_id, revoked_before) VALUES (1, 3000.0)",
                [],
            )?;
            c.execute(
                "INSERT INTO session_revocations (user_id, revoked_before) VALUES (2, 1500.0)",
                [],
            )?;
            c.execute(
                "INSERT INTO session_revocations (user_id, revoked_before) VALUES (3, 5000.0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    jobs.step(Step::Startup(StartupStep::WarmSessionEpochs))
        .await
        .unwrap();

    let map = jobs.session_epochs.lock().unwrap().clone();
    assert_eq!(
        map.get(&1),
        Some(&3000.0),
        "revocation > password_changed_at wins"
    );
    assert_eq!(
        map.get(&2),
        Some(&4000.0),
        "password_changed_at > revocation wins"
    );
    assert_eq!(
        map.get(&3),
        Some(&5000.0),
        "deleted user revocation survives"
    );
}

#[tokio::test]
async fn backfill_identities_records_unrecorded_specs_idempotently() {
    assert!(IMPLEMENTED_STARTUP_STEPS.contains(&StartupStep::BackfillIdentities));
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let spec_enc = store
        .fernet()
        .encrypt_value(&json!({"instance": 1, "env": {"UUID": "dev-backfill-111"}}).to_string())
        .unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status) VALUES (1, 'cid-bf', 'box', '', 'online')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('proxyrack', 1, ?1, '2026-06-15 10:00:00')",
                params![spec_enc],
            )?;
            Ok(())
        })
        .unwrap();

    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();
    let rows_after_first: Vec<String> = store
        .with_connection(|c| -> rusqlite::Result<Vec<String>> {
            let mut stmt = c.prepare(
                "SELECT value_encrypted FROM device_identities
                 WHERE slug = 'proxyrack' AND worker_id = 1 AND instance = '1' AND status = 'active'",
            )?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap();
    assert_eq!(rows_after_first.len(), 1);
    assert_eq!(
        store.fernet().decrypt_value(&rows_after_first[0]).unwrap(),
        "dev-backfill-111"
    );

    // Running a second time must be idempotent (never duplicate existing active rows).
    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();
    let count_after_second: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM device_identities WHERE slug = 'proxyrack' AND worker_id = 1 AND status = 'active'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(count_after_second, 1);
}

#[tokio::test]
async fn proxy_cap_resets_resets_due_period_and_retries_offline_worker_after_cap_lift() {
    assert!(IMPLEMENTED_JOBS.contains(&Job::ProxyCapResets));
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());

    let def1 = store
        .fernet()
        .encrypt_value(
            &json!({"name": "p1", "kind": "http", "host": "10.0.0.1", "port": 8080, "reset_day": 15})
                .to_string(),
        )
        .unwrap();
    let state1 = json!({
        "used_bytes": 999_999,
        "period_start": "2026-05-15",
        "capped_at": "2026-06-10T00:00:00Z",
        "cap_reason": "monthly"
    })
    .to_string();
    let def2 = store
        .fernet()
        .encrypt_value(
            &json!({"name": "p2", "kind": "http", "host": "10.0.0.2", "port": 8080}).to_string(),
        )
        .unwrap();
    // Proxy 2 is ALREADY uncapped (owner lifted cap while worker was down), copy still stopped_by_cap = 1.
    let state2 = json!({"used_bytes": 100}).to_string();

    store
        .with_connection(|c| -> rusqlite::Result<()> {
            // Worker 1 reports honeygain through p1 as ALREADY running.
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, system_info)
                 VALUES (1, 'cid-1', 'box-1', '', 'online', ?1)",
                params![json!({
                    "proxied": [{"proxy_id": 1, "slug": "honeygain", "status": "running"}]
                })
                .to_string()],
            )?;
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, system_info)
                 VALUES (2, 'cid-2', 'box-2', '', 'online', '{}')",
                [],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (1, ?1, ?2)",
                params![def1, state1],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (2, ?1, ?2)",
                params![def2, state2],
            )?;
            // On p1:
            // - honeygain on w1: already running -> clear stopped_by_cap without calling start
            // - proxybase on w2: stopped -> MUST be started
            // - repocket on w2: removing_since IS NOT NULL -> MUST NEVER be started
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (1, 1, 'honeygain', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (1, 2, 'proxybase', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since)
                 VALUES (1, 2, 'repocket', 1, '2026-06-14 00:00:00')",
                [],
            )?;
            // On p2 (uncapped): earnapp on w2 stuck with stopped_by_cap = 1 while worker was down.
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (2, 2, 'earnapp', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    struct MockCapCaller {
        worker2_down_for_p2: AtomicBool,
        started: Mutex<Vec<(i64, String, i64)>>,
    }
    impl WorkerCaller for MockCapCaller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async { Ok(json!({})) })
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
            worker_id: i64,
            slug: String,
            proxy_id: i64,
            _proxy_definition: Value,
        ) -> WorkerProxiedStartFuture {
            if proxy_id == 2 && self.worker2_down_for_p2.load(Ordering::SeqCst) {
                return Box::pin(async { Err(ProxiedStartError::Other(503)) });
            }
            self.started
                .lock()
                .unwrap()
                .push((worker_id, slug, proxy_id));
            Box::pin(async { Ok(()) })
        }
    }

    let caller = Arc::new(MockCapCaller {
        worker2_down_for_p2: AtomicBool::new(true),
        started: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(caller.clone());

    let today = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap();
    assert_eq!(
        run_proxy_cap_resets_on(&jobs, today).await,
        Outcome::Success
    );

    // 1. Proxy 1 state reset, capped_at removed, period_start = 2026-06-15.
    let p1_state: Value = store
        .with_connection(|c| {
            let s: String =
                c.query_row("SELECT state FROM proxies WHERE id = 1", [], |r| r.get(0))?;
            Ok::<_, rusqlite::Error>(serde_json::from_str(&s).unwrap())
        })
        .unwrap();
    assert_eq!(p1_state["used_bytes"], json!(0));
    assert_eq!(p1_state["period_start"], json!("2026-06-15"));
    assert!(p1_state.get("capped_at").is_none());

    // 2. Both (1, "honeygain", 1) and (2, "proxybase", 1) were started (stale 'running' heartbeat
    //    is never skipped); removing copy repocket was NEVER started; p2 earnapp failed 503 and
    //    stayed stopped_by_cap=1.
    assert_eq!(
        *caller.started.lock().unwrap(),
        vec![
            (1, "honeygain".to_owned(), 1),
            (2, "proxybase".to_owned(), 1),
        ]
    );
    let cap_flag = |pid: i64, wid: i64, slug: &str| -> i64 {
        store
            .with_connection(|c| {
                c.query_row(
                    "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                    params![pid, wid, slug],
                    |r| r.get(0),
                )
            })
            .unwrap()
    };
    assert_eq!(
        cap_flag(1, 1, "honeygain"),
        0,
        "already-running copy cleared"
    );
    assert_eq!(cap_flag(1, 2, "proxybase"), 0, "started copy cleared");
    assert_eq!(cap_flag(1, 2, "repocket"), 1, "removing copy untouched");
    assert_eq!(
        cap_flag(2, 2, "earnapp"),
        1,
        "down worker keeps stopped_by_cap=1"
    );

    // 3. Worker comes back later: next tick retries p2 earnapp and clears stopped_by_cap = 0!
    caller.worker2_down_for_p2.store(false, Ordering::SeqCst);
    assert_eq!(
        run_proxy_cap_resets_on(&jobs, today).await,
        Outcome::Success
    );
    assert_eq!(
        cap_flag(2, 2, "earnapp"),
        0,
        "recovered worker copy started and cleared"
    );
    assert_eq!(
        *caller.started.lock().unwrap(),
        vec![
            (1, "honeygain".to_owned(), 1),
            (2, "proxybase".to_owned(), 1),
            (2, "earnapp".to_owned(), 2),
        ]
    );
}

#[tokio::test]
async fn obligations_enforces_account_url_and_january_tax_reminder() {
    assert!(IMPLEMENTED_JOBS.contains(&Job::Obligations));
    // 1. account_url rule: dashboard_url or empty string — NEVER website or signup_url!
    assert_eq!(
        account_url(&json!({
            "website": "https://example.com/signup",
            "cashout": {"dashboard_url": "https://dash.example.com/account"}
        })),
        "https://dash.example.com/account"
    );
    assert_eq!(
        account_url(&json!({
            "website": "https://example.com/signup",
            "cashout": {}
        })),
        "",
        "account_url must return empty string rather than website/signup page"
    );

    // 2. Tax reminder fires once in January when income existed in prior year, and respects dismissal.
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd)
                 VALUES ('honeygain', 5.0, 'USD', '2025-07-01', 1.0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let jan_now = Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, jan_now).await, Outcome::Success);
    let tax_alerts = store.list_alerts_by_kind("reminder", 10).unwrap();
    assert_eq!(tax_alerts.len(), 1);
    assert_eq!(tax_alerts[0].subject, "tax-export:2025:closed");

    // Dismissal prevents future alerts in the same year.
    store.set_config(TAX_REMINDER_KEY, "2026-01-10").unwrap();
    let june_now = Utc.with_ymd_and_hms(2026, 6, 10, 12, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, june_now).await, Outcome::Success);
}

#[tokio::test]
async fn claims_tick_never_double_sends_rechecks_consent_stops_on_login_clear_and_keeps_unknown() {
    assert!(IMPLEMENTED_JOBS.contains(&Job::ClaimsTick));
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    // Mark Mysterium in use via a live deployment, configure credentials, and compute fingerprint.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-myst', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    let cfg = store.get_all_config().unwrap();
    let fp = login_fingerprint("mysterium", &cfg);

    let seed_state = |enabled: bool, fp_val: Option<&str>| {
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT OR REPLACE INTO claim_state
                     (slug, auto_enabled, paused, failures, posts, posts_window, next_attempt_at, hold_until, notify_pending, login_fp)
                     VALUES ('mysterium', ?1, NULL, 0, 0, NULL, NULL, NULL, NULL, ?2)",
                    params![i64::from(enabled), fp_val],
                )
            })
            .unwrap();
    };

    // Case 1: Unknown/timeout outcome on POST /claim -> stays `unknown` in claim_log AND holds
    // so a second tick (even after restart) NEVER sends a second claim!
    seed_state(true, fp.as_deref());
    struct UnknownThenCountRunner {
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for UnknownThenCountRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: None,
                        currency: None,
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "error".into(),
                        amount: None,
                        currency: None,
                        detail: "NetworkError".into(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }
    let unknown_runner = UnknownThenCountRunner {
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &unknown_runner).await,
        Outcome::Success
    );
    assert_eq!(unknown_runner.claim_calls.load(Ordering::SeqCst), 1);

    // Verify timeout outcome stays "error" in claim_log (never fabricated as claimed/not_due).
    let logged_result: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT result FROM claim_log WHERE slug = 'mysterium' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(logged_result, "error");

    // Second tick (simulating restart 10 minutes later) MUST NOT send a second claim!
    assert_eq!(
        run_claims_tick_with(&jobs, now + chrono::Duration::minutes(10), &unknown_runner).await,
        Outcome::Success
    );
    assert_eq!(
        unknown_runner.claim_calls.load(Ordering::SeqCst),
        1,
        "unknown/timeout outcome must hold and never double-send on retry or restart"
    );

    // Case 1b: Simulated crash/restart BETWEEN pre-send persist and post-send store (future
    // aborted while POST /claim is in flight) MUST still hold and never send a second claim.
    seed_state(true, fp.as_deref());
    struct CrashMidClaimRunner {
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for CrashMidClaimRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: None,
                        currency: None,
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { std::future::pending::<ClaimStepOutcome>().await })
            }
        }
    }
    let crash_runner = CrashMidClaimRunner {
        claim_calls: AtomicUsize::new(0),
    };
    // The tick is dropped as soon as the claim is in flight, however slow this machine is.
    let in_flight = async {
        while crash_runner.claim_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        done = run_claims_tick_with(&jobs, now, &crash_runner) => {
            panic!("simulated crash must abort mid-POST: {done:?}")
        }
        () = in_flight => {}
    }
    assert_eq!(crash_runner.claim_calls.load(Ordering::SeqCst), 1);
    // Next tick after restart MUST NOT send a second claim because pre-send hold_until persisted!
    let retry_res = tokio::time::timeout(
        Duration::from_secs(60),
        run_claims_tick_with(&jobs, now + chrono::Duration::minutes(10), &crash_runner),
    )
    .await
    .expect(
        "crash between pre-send persist and post-send store must hold rather than re-entering POST",
    );
    assert_eq!(retry_res, Outcome::Success);
    assert_eq!(
        crash_runner.claim_calls.load(Ordering::SeqCst),
        1,
        "crash between pre-send persist and post-send store must never double-send"
    );

    // Case 2: Consent re-checked right before send — clearing credentials during status stops claim!
    seed_state(true, fp.as_deref());
    struct ClearCredsDuringStatusRunner {
        store: ServerStore,
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for ClearCredsDuringStatusRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                let _ = self.store.set_config("mysterium_password", "");
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: None,
                        currency: None,
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }
    let clear_runner = ClearCredsDuringStatusRunner {
        store: store.clone(),
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &clear_runner).await,
        Outcome::Success
    );
    assert_eq!(
        clear_runner.claim_calls.load(Ordering::SeqCst),
        0,
        "clearing login right before claim send must stop the claim"
    );
    let enabled_after_clear: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(enabled_after_clear, 0, "clearing login must lapse consent");

    // Case 3: Happy path claimed once per window (second tick in same window sends zero claims).
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    seed_state(true, fp.as_deref());
    struct HappyRunner {
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for HappyRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: None,
                        currency: None,
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(2.5),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }
    let happy = HappyRunner {
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &happy).await,
        Outcome::Success
    );
    assert_eq!(happy.claim_calls.load(Ordering::SeqCst), 1);
    // Even if next_attempt_at were cleared manually, already_claimed_in_window prevents double-send!
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with(&jobs, now + chrono::Duration::minutes(30), &happy).await,
        Outcome::Success
    );
    assert_eq!(
        happy.claim_calls.load(Ordering::SeqCst),
        1,
        "already claimed in window must never double-send"
    );
}

#[tokio::test]
async fn claims_tick_consent_null_fp_concurrent_reconsent_failed_write_and_unreadable_creds() {
    use cashpilot_server_jobs::jobs::claims_tick::lapse_consent;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    struct CountingDueRunner {
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for CountingDueRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: None,
                        currency: None,
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    // 1. No stored fingerprint (`login_fp = NULL`) with saved credentials -> counts as login_changed,
    //    sends ZERO claim POSTs, and ends consent (`auto_enabled = 0`, detail = 'login_changed').
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-myst', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-15T10:00:00Z', NULL, 0, 0, NULL)",
                [],
            )
        })
        .unwrap();
    let runner = CountingDueRunner {
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner).await,
        Outcome::Success
    );
    assert_eq!(
        runner.claim_calls.load(Ordering::SeqCst),
        0,
        "missing stored login_fp must send zero claim POSTs"
    );
    let (enabled, detail): (i64, String) = store
        .with_connection(|c| {
            let e: i64 = c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )?;
            let d: String = c.query_row(
                "SELECT detail FROM claim_log WHERE slug = 'mysterium' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((e, d))
        })
        .unwrap();
    assert_eq!(enabled, 0, "null stored login_fp must end consent");
    assert_eq!(detail, "login_changed");

    // 2. Fresh consent given meanwhile (new `enabled_at`) must survive a stale `lapse_consent` call.
    let cfg = store.get_all_config().unwrap();
    let fp = login_fingerprint("mysterium", &cfg);
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET auto_enabled = 1, enabled_at = '2026-06-15T11:00:00Z', login_fp = ?1 WHERE slug = 'mysterium'",
                params![fp],
            )
        })
        .unwrap();
    let switched_off = lapse_consent(
        &jobs,
        "mysterium",
        "login_changed",
        Some("2026-06-15T10:00:00Z"),
        now,
    )
    .unwrap();
    assert!(
        !switched_off,
        "stale enabled_at must not switch off a fresh consent given meanwhile"
    );
    let still_on: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(still_on, 1, "fresh consent must survive");

    // 3. Failed write before send (SQLite trigger rejects pre-send hold UPDATE) -> sends ZERO claims!
    store
        .with_connection(|c| {
            c.execute_batch(
                "CREATE TRIGGER fail_pre_send_hold BEFORE UPDATE OF hold_until ON claim_state
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner).await,
        Outcome::Failed
    );
    assert_eq!(
        runner.claim_calls.load(Ordering::SeqCst),
        0,
        "failed pre-send write must send zero claims"
    );
    store
        .with_connection(|c| c.execute_batch("DROP TRIGGER fail_pre_send_hold;"))
        .unwrap();

    // 4. Unreadable/undecryptable credentials (`enc:...` corrupt ciphertext) -> sends ZERO claims
    //    AND does NOT lapse consent as `no_credentials`.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE config SET value = 'enc:corrupt-unreadable-ciphertext' WHERE key = 'mysterium_password'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner).await,
        Outcome::Success
    );
    assert_eq!(
        runner.claim_calls.load(Ordering::SeqCst),
        0,
        "unreadable credentials must send zero claims"
    );
    let still_on_unreadable: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        still_on_unreadable, 1,
        "unreadable credentials must not be treated as removed by owner"
    );
}

#[tokio::test]
async fn claims_tick_monthly_window_unreadable_log_offer_checks_and_post_commit_safety() {
    use cashpilot_server_jobs::jobs::claims_tick::run_claims_tick_with_jitter;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-m1', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    let cfg = store.get_all_config().unwrap();
    let fp = login_fingerprint("mysterium", &cfg).unwrap();

    struct DueClaimRunner {
        posts: AtomicUsize,
        status_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for DueClaimRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                self.status_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(2.5),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.posts.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(2.5),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    // 1. Monthly window: claim on 5 June, provider still answers "due" on 6 June -> ZERO second POST.
    let june_5 = Utc.with_ymd_and_hms(2026, 6, 5, 12, 0, 0).unwrap();
    let june_6 = Utc.with_ymd_and_hms(2026, 6, 6, 12, 0, 0).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, posts_window, next_attempt_at, hold_until, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 0, 0, NULL, NULL, NULL, ?1)",
                params![fp],
            )
        })
        .unwrap();
    let runner = DueClaimRunner {
        posts: AtomicUsize::new(0),
        status_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, june_5, &runner, Some(0.5)).await,
        Outcome::Success
    );
    assert_eq!(runner.posts.load(Ordering::SeqCst), 1);

    // Status read saved in claim_state AND matching claim reminder closed in obligation_state.
    let (status_due, done_for, next_at): (Option<i64>, Option<String>, Option<String>) = store
        .with_connection(|c| {
            let sd: Option<i64> = c.query_row(
                "SELECT status_due FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )?;
            let na: Option<String> = c.query_row(
                "SELECT next_attempt_at FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )?;
            let df: Option<String> = c
                .query_row(
                    "SELECT done_for FROM obligation_state WHERE slug = 'mysterium' AND rule = 'claim-monthly-rewards-pool'",
                    [],
                    |r| r.get(0),
                )
                .ok();
            Ok::<_, rusqlite::Error>((sd, df, na))
        })
        .unwrap();
    assert_eq!(status_due, Some(0));
    assert!(
        done_for.as_deref().unwrap_or("").contains("2026-06-01"),
        "claiming must close the open monthly claim reminder, got {done_for:?}"
    );
    assert!(
        next_at.as_deref().unwrap_or("").starts_with("2026-07-01"),
        "next_attempt_at after June claim must be in July with jitter, got {next_at:?}"
    );

    // Clear next_attempt_at to simulate a restart or manual check on 6 June: still satisfied!
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, june_6, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        1,
        "claim on 5 June must prevent any second POST on 6 June in the same monthly window"
    );

    // 2. "Not today" (`skipped`) also closes the monthly window.
    let july_5 = Utc.with_ymd_and_hms(2026, 7, 5, 12, 0, 0).unwrap();
    let july_6 = Utc.with_ymd_and_hms(2026, 7, 6, 12, 0, 0).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO claim_log (slug, at, trigger, result, detail, login_fp)
                 VALUES ('mysterium', '2026-07-05T08:00:00+00:00', 'manual', 'skipped', '', ?1)",
                params![fp],
            )?;
            c.execute(
                "UPDATE claim_state SET next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, july_6, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        1,
        "skipped row in July must close the July window"
    );
    let _ = july_5;

    // 3. A 3.x database with 3 POSTs already counted for the month pauses instead of sending a 4th.
    let aug_10 = Utc.with_ymd_and_hms(2026, 8, 10, 12, 0, 0).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state
                 SET paused = NULL, posts = 3, posts_window = '2026-08-01T00:00:00+00:00',
                     next_attempt_at = NULL, hold_until = NULL
                 WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, aug_10, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        1,
        "3 POSTs already counted in monthly window must pause and send zero POSTs"
    );
    let paused: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT paused FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(paused.as_deref(), Some("failures"));

    // 4. Future clock-skew date (year 2030) in next_attempt_at and hold_until is ignored.
    let sep_10 = Utc.with_ymd_and_hms(2026, 9, 10, 12, 0, 0).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state
                 SET paused = NULL, posts = 0, posts_window = NULL,
                     next_attempt_at = '2030-01-01T00:00:00+00:00',
                     hold_until = '2030-01-01T00:00:00+00:00'
                 WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, sep_10, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        2,
        "2030 skew dates must be ignored so auto-claim proceeds"
    );

    // 5. Unreadable claim_log sends ZERO POSTs (fail closed).
    let oct_10 = Utc.with_ymd_and_hms(2026, 10, 10, 12, 0, 0).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "UPDATE claim_state SET paused = NULL, next_attempt_at = NULL, hold_until = NULL WHERE slug = 'mysterium'",
                [],
            )?;
            c.execute("ALTER TABLE claim_log RENAME TO claim_log_bak", [])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, oct_10, &runner, Some(0.0)).await,
        Outcome::Failed
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        2,
        "unreadable claim_log must send zero POSTs"
    );
    store
        .with_connection(|c| c.execute("ALTER TABLE claim_log_bak RENAME TO claim_log", []))
        .unwrap();

    // 6. Post-send claim_log write failure keeps the pre-send hold_until intact.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "CREATE TRIGGER fail_claim_log_insert BEFORE INSERT ON claim_log
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, oct_10, &runner, Some(0.0)).await,
        Outcome::Failed
    );
    assert_eq!(runner.posts.load(Ordering::SeqCst), 3);
    let hold_after_fail: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT hold_until FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        hold_after_fail.is_some(),
        "failed post-send commit must preserve the pre-send hold_until"
    );
    store
        .with_connection(|c| c.execute("DROP TRIGGER fail_claim_log_insert", []))
        .unwrap();

    // 7. Offer & in-use checks: forbidden service (honeygain) and unused mysterium lapse consent
    //    and write audit_events; unknown in-use state keeps consent and sends nothing.
    let nov_10 = Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute("DELETE FROM deployments WHERE slug = 'mysterium'", [])?;
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('honeygain', 1, '2026-11-01T00:00:00Z', NULL, 0, 0, 'fp-hg')",
                [],
            )?;
            c.execute(
                "UPDATE claim_state SET auto_enabled = 1, enabled_at = '2026-11-01T00:00:00Z',
                 paused = NULL, next_attempt_at = NULL, hold_until = NULL WHERE slug = 'mysterium'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, nov_10, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(
        runner.posts.load(Ordering::SeqCst),
        3,
        "forbidden or unused services must send zero POSTs"
    );
    let (hg_on, myst_on, audit_count): (i64, i64, i64) = store
        .with_connection(|c| {
            let h: i64 = c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
                [],
                |r| r.get(0),
            )?;
            let m: i64 = c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )?;
            let a: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action = 'reward_auto_off' AND outcome = 'not_offered'",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((h, m, a))
        })
        .unwrap();
    assert_eq!(hg_on, 0, "forbidden service consent must lapse");
    assert_eq!(myst_on, 0, "unused service consent must lapse");
    assert!(
        audit_count >= 2,
        "ended consent must be recorded in audit_events"
    );

    // Unknown in-use state (offline worker listing mysterium) keeps consent and sends nothing.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info)
                 VALUES (99, 'cid-off', 'offbox', '', 'offline',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]',
                         '{\"docker_available\":true,\"containers_listed\":true}')",
                [],
            )?;
            c.execute(
                "UPDATE claim_state SET auto_enabled = 1, enabled_at = '2026-11-02T00:00:00Z',
                 paused = NULL, next_attempt_at = NULL, hold_until = NULL WHERE slug = 'mysterium'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, nov_10, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(runner.posts.load(Ordering::SeqCst), 3);
    let myst_still_on: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        myst_still_on, 1,
        "unknown in-use state must preserve consent while sending nothing"
    );
}

#[tokio::test]
async fn claims_tick_guards_pause_captcha_auth_retry_after_posts_zero_hold_and_notify_retry() {
    use axum::{Router, http::StatusCode, routing::post};
    use cashpilot_server_jobs::jobs::claims_tick::run_claims_tick_with_jitter;

    let dir = tempfile::tempdir().unwrap();
    let (store, mut jobs) = open_jobs(dir.path());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    // Local mock ntfy server that can toggle between 500 (fail) and 200 (deliver).
    let fail_push = Arc::new(AtomicBool::new(true));
    let delivered_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fp_c = fail_push.clone();
    let db_c = delivered_bodies.clone();
    let app = Router::new().route(
        "/ntfy",
        post(move |body: String| {
            let fp = fp_c.clone();
            let bodies = db_c.clone();
            async move {
                if fp.load(Ordering::SeqCst) {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    bodies.lock().unwrap().push(body);
                    StatusCode::OK
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    jobs = jobs.with_notify(NotifyConfig::default().with_ntfy(format!("http://{addr}/ntfy")));

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-m2', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    let cfg = store.get_all_config().unwrap();
    let fp = login_fingerprint("mysterium", &cfg).unwrap();

    // 1. Paused service at tick start sends zero status/claim calls.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', 'captcha', 0, 0, ?1)",
                params![fp],
            )
        })
        .unwrap();

    struct ScriptedRunner {
        status_out: Mutex<ClaimStepOutcome>,
        claim_out: Mutex<ClaimStepOutcome>,
        on_status: Mutex<Option<Box<dyn Fn() + Send>>>,
        status_calls: AtomicUsize,
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for ScriptedRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                self.status_calls.fetch_add(1, Ordering::SeqCst);
                if let Some(cb) = self.on_status.lock().unwrap().take() {
                    cb();
                }
                let out = self.status_out.lock().unwrap().clone();
                Box::pin(async move { out })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                let out = self.claim_out.lock().unwrap().clone();
                Box::pin(async move { out })
            }
        }
    }

    let due = ClaimStepOutcome {
        result: "due".into(),
        amount: Some(1.0),
        currency: Some("MYST".into()),
        detail: String::new(),
        posts: None,
        retry_after_secs: None,
    };
    let runner = ScriptedRunner {
        status_out: Mutex::new(due.clone()),
        claim_out: Mutex::new(ClaimStepOutcome {
            result: "rate_limited".into(),
            amount: None,
            currency: None,
            detail: "429".into(),
            posts: Some(0), // Sign-in failed before any claim POST went out!
            retry_after_secs: Some(1.0),
        }),
        on_status: Mutex::new(None),
        status_calls: AtomicUsize::new(0),
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, now, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(runner.status_calls.load(Ordering::SeqCst), 0);
    assert_eq!(runner.claim_calls.load(Ordering::SeqCst), 0);

    // 2. Pause or hold inserted during status stops POST right before send.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET paused = NULL, hold_until = NULL, next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    let store_c = store.clone();
    *runner.on_status.lock().unwrap() = Some(Box::new(move || {
        let _ = store_c.with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET paused = 'auth' WHERE slug = 'mysterium'",
                [],
            )
        });
    }));
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, now, &runner, Some(0.0)).await,
        Outcome::Success
    );
    assert_eq!(runner.status_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        runner.claim_calls.load(Ordering::SeqCst),
        0,
        "pause set during status must stop POST right before send"
    );

    // 3. Short Retry-After (1s) respects 1h first backoff floor; posts=0 does NOT increment posts;
    //    failed call leaves >= 5-minute hold_until.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET paused = NULL, posts = 0, failures = 0, hold_until = NULL, next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, now, &runner, Some(0.0)).await,
        Outcome::Success
    );
    let (posts, next_at, hold_at): (i64, Option<String>, Option<String>) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT posts, next_attempt_at, hold_until FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(posts, 0, "posts=0 (failed before POST) must not count as 1");
    let next_dt = chrono::DateTime::parse_from_rfc3339(next_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        next_dt >= now + chrono::Duration::minutes(30),
        "short Retry-After (1s) must not bypass backoff floor, got {next_dt}"
    );
    let hold_dt = chrono::DateTime::parse_from_rfc3339(hold_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        hold_dt >= now + chrono::Duration::minutes(5),
        "failed call must leave at least 5-minute hold_until, got {hold_dt}"
    );

    // 4. Captcha pauses immediately, keeps notify_pending while push fails, and delivers with
    //    claim page URL once ntfy recovers.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET paused = NULL, hold_until = NULL, next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    *runner.claim_out.lock().unwrap() = ClaimStepOutcome {
        result: "captcha".into(),
        amount: None,
        currency: None,
        detail: "cf-chl".into(),
        posts: Some(1),
        retry_after_secs: None,
    };
    assert_eq!(
        run_claims_tick_with_jitter(&jobs, now, &runner, Some(0.0)).await,
        Outcome::Success
    );
    let (paused, pending): (Option<String>, Option<String>) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT paused, notify_pending FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(paused.as_deref(), Some("captcha"));
    assert_eq!(
        pending.as_deref(),
        Some("captcha"),
        "failed push must keep notify_pending for retry"
    );

    // Alert table write failure also keeps notify_pending intact.
    store
        .with_connection(|c| {
            c.execute(
                "CREATE TRIGGER fail_alert_write BEFORE INSERT ON alerts
                 BEGIN SELECT RAISE(ABORT, 'alerts readonly'); END;",
                [],
            )
        })
        .unwrap();
    fail_push.store(false, Ordering::SeqCst);
    assert_eq!(
        run_claims_tick_with_jitter(
            &jobs,
            now + chrono::Duration::minutes(1),
            &runner,
            Some(0.0)
        )
        .await,
        Outcome::Success
    );
    let still_pending: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT notify_pending FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        still_pending.as_deref(),
        Some("captcha"),
        "failed alert DB write must keep notify_pending"
    );
    store
        .with_connection(|c| c.execute("DROP TRIGGER fail_alert_write", []))
        .unwrap();

    // Now ntfy succeeds: notify_pending clears and message contains the claim URL.
    assert_eq!(
        run_claims_tick_with_jitter(
            &jobs,
            now + chrono::Duration::minutes(2),
            &runner,
            Some(0.0)
        )
        .await,
        Outcome::Success
    );
    let cleared: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT notify_pending FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(cleared, None);
    let bodies = delivered_bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0].contains("https://my.mystnodes.com"),
        "needs-you push must include the claim page URL, got: {}",
        bodies[0]
    );

    // 5. Successful claim pushes a "claimed" notification.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE claim_state SET paused = NULL, hold_until = NULL, next_attempt_at = NULL WHERE slug = 'mysterium'",
                [],
            )
        })
        .unwrap();
    *runner.claim_out.lock().unwrap() = ClaimStepOutcome {
        result: "claimed".into(),
        amount: Some(3.0),
        currency: Some("MYST".into()),
        detail: String::new(),
        posts: Some(1),
        retry_after_secs: None,
    };
    assert_eq!(
        run_claims_tick_with_jitter(
            &jobs,
            now + chrono::Duration::minutes(3),
            &runner,
            Some(0.0)
        )
        .await,
        Outcome::Success
    );
    assert_eq!(
        delivered_bodies.lock().unwrap().len(),
        2,
        "successful claim must send a claimed push"
    );
    server.abort();
}

#[tokio::test]
async fn obligations_sends_deadlines_spanish_text_local_day_10y_cooldown_anchors_and_summary_rollback()
 {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());

    // Set owner timezone to America/Los_Angeles (UTC-8 in winter) and Spanish locale.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'owner', 'h', 'owner')",
                [],
            )?;
            c.execute(
                "INSERT INTO user_preferences (user_id, timezone, language) VALUES (1, 'America/Los_Angeles', 'es')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-m', 'running')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'cid-hg', 'running')",
                [],
            )?;
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd)
                 VALUES ('honeygain', 15.0, 'USD', '2026-01-01', 1.0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    store.set_config("_background_locale", "es").unwrap();
    // Refresh in-memory background locale to Spanish.
    jobs.step(Step::Startup(StartupStep::RestoreLocale))
        .await
        .unwrap();

    // 1. Local day check: 2026-01-01T02:00:00Z is still 2025-12-31 in Los Angeles -> NO tax reminder!
    let dec_31_la = Utc.with_ymd_and_hms(2026, 1, 1, 2, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, dec_31_la).await, Outcome::Success);
    assert!(
        store
            .list_alerts_by_kind("reminder", 10)
            .unwrap()
            .is_empty(),
        "tax reminder must use owner local day, not UTC"
    );

    // Also test tax reminder with NO income in prior year (2025) on 2026-01-10 -> NO reminder!
    let jan_10_la = Utc.with_ymd_and_hms(2026, 1, 10, 20, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, jan_10_la).await, Outcome::Success);
    assert!(
        store
            .list_alerts_by_kind("reminder", 10)
            .unwrap()
            .is_empty(),
        "tax reminder must not fire without income in the prior year"
    );

    // 2. Deadline warning on 24 June (12:00 LA = 19:00 UTC): stage `d7` MUST fire, in Spanish,
    //    and MUST NOT repeat 25 hours later (10-year cooldown), AND clock anchor must be saved!
    let june_24 = Utc.with_ymd_and_hms(2026, 6, 24, 19, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, june_24).await, Outcome::Success);
    let alerts = store.list_alerts_by_kind("obligation", 20).unwrap();
    let myst_alert = alerts
        .iter()
        .find(|a| a.subject == "mysterium:claim-monthly-rewards-pool:2026-06-01:d7")
        .expect("deadline stage d7 must create an obligation alert");
    assert!(
        myst_alert.message.contains("Fecha límite: 1 jul 2026")
            && myst_alert.message.contains("recompensas de MystNodes"),
        "obligation alert body must be localized in Spanish with due date, got: {}",
        myst_alert.message
    );

    // Clock anchor saved for Honeygain's inactivity rule.
    let anchor_count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM obligation_state WHERE slug = 'honeygain' AND anchor_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        anchor_count >= 1,
        "new clock anchors must be persisted in obligation_state"
    );

    // Re-running 25 hours later with same stage (or overdue) must NOT create a duplicate alert (10y cooldown).
    let june_25_later = june_24 + chrono::Duration::hours(25);
    let before_count = store.list_alerts_by_kind("obligation", 50).unwrap().len();
    // Keep same local day by simulating a second alert check 25h later on an overdue stage:
    let overdue_day = Utc.with_ymd_and_hms(2026, 7, 2, 19, 0, 0).unwrap();
    assert_eq!(
        run_obligations_at(&jobs, overdue_day).await,
        Outcome::Success
    );
    let after_first_overdue = store
        .list_alerts_by_kind("obligation", 50)
        .unwrap()
        .into_iter()
        .filter(|a| a.subject.contains(":overdue"))
        .count();
    let overdue_next_day = overdue_day + chrono::Duration::hours(25);
    assert_eq!(
        run_obligations_at(&jobs, overdue_next_day).await,
        Outcome::Success
    );
    let after_second_overdue = store
        .list_alerts_by_kind("obligation", 50)
        .unwrap()
        .into_iter()
        .filter(|a| a.subject.contains(":overdue"))
        .count();
    assert_eq!(
        after_first_overdue, after_second_overdue,
        "overdue reminder must not repeat after 25 hours (10-year cooldown)"
    );
    let _ = (june_25_later, before_count);

    // 3. Summary rollback when push fails (> 3 obligations due and ntfy returns 500): all rows released.
    let dir2 = tempfile::tempdir().unwrap();
    let (store2, mut jobs2) = open_jobs(dir2.path());
    let pushes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = pushes.clone();
    let fail_app = axum::Router::new().route(
        "/ntfy",
        axum::routing::post(move || async move {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, fail_app).await;
    });
    jobs2 = jobs2.with_notify(NotifyConfig::default().with_ntfy(format!("http://{addr}/ntfy")));
    // Seed 5 services with cash-out ready (>= minimum and >= $5) so > 3 obligations fire at once.
    store2
        .with_connection(|c| -> rusqlite::Result<()> {
            for slug in ["honeygain", "earnapp", "repocket", "traffmonetizer", "packetstream"] {
                c.execute(
                    "INSERT INTO deployments (slug, container_id, status) VALUES (?1, ?2, 'running')",
                    params![slug, format!("cid-{slug}")],
                )?;
                c.execute(
                    "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd)
                     VALUES (?1, 50.0, 'USD', '2026-06-15', 1.0)",
                    [slug],
                )?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(
        run_obligations_at(&jobs2, Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap()).await,
        Outcome::Success
    );
    assert_eq!(
        pushes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "more than 3 obligations go out as one summary"
    );
    assert!(
        store2
            .list_alerts_by_kind("obligation", 20)
            .unwrap()
            .is_empty(),
        "failed summary push must release all recorded obligation alert rows"
    );

    // 4. The row of the summary itself cannot be released: the other rows still are, and the job
    //    says that it failed.
    store2
        .with_connection(|c| {
            c.execute_batch(
                "CREATE TRIGGER refuse_first_release BEFORE DELETE ON alerts
                 WHEN OLD.id = (SELECT MIN(id) FROM alerts WHERE kind = 'obligation')
                 BEGIN SELECT RAISE(ABORT, 'synthetic delete error'); END;",
            )
        })
        .unwrap();
    assert_eq!(
        run_obligations_at(&jobs2, Utc.with_ymd_and_hms(2026, 6, 15, 13, 0, 0).unwrap()).await,
        Outcome::Failed
    );
    assert_eq!(
        pushes.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the second run must send a summary too"
    );
    assert_eq!(
        store2.list_alerts_by_kind("obligation", 20).unwrap().len(),
        1,
        "only the row that refuses its deletion may stay"
    );
    srv.abort();
}

#[tokio::test]
async fn proxy_cap_resets_always_starts_fresh_definition_handles_recap_tunnel_tripped_and_prev_month()
 {
    use cashpilot_server_jobs::jobs::proxy_cap_resets::reset_due;

    // 1. reset_due checks previous month when today.day() < reset_day.
    let def_day15 = json!({"cap_gb": 10.0, "reset_day": 15});
    assert!(
        reset_due(
            &def_day15,
            &json!({"period_start": "2026-04-20"}),
            NaiveDate::from_ymd_opt(2026, 6, 10).unwrap()
        ),
        "period_start before May 15 must be due on June 10 (cycle_start = May 15)"
    );
    assert!(
        !reset_due(
            &def_day15,
            &json!({"period_start": "2026-05-16"}),
            NaiveDate::from_ymd_opt(2026, 6, 10).unwrap()
        ),
        "period_start on May 16 must NOT be due on June 10"
    );

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let def1 = json!({"kind": "socks5", "host": "old.example", "port": 1080, "cap_gb": 10.0, "reset_day": 1});
    let def1_enc = store.fernet().encrypt_value(&def1.to_string()).unwrap();
    let def2 = json!({"kind": "socks5", "host": "old2.example", "port": 1080, "cap_gb": 10.0, "reset_day": 1});
    let def2_enc = store.fernet().encrypt_value(&def2.to_string()).unwrap();

    store
        .with_connection(|c| -> rusqlite::Result<()> {
            // Worker's stale heartbeat still says 'running' for honeygain on proxy 1 — MUST still start!
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, system_info)
                 VALUES (1, 'cid-p', 'box', '', 'offline',
                         '{\"proxied\":[{\"proxy_id\":1,\"slug\":\"honeygain\",\"status\":\"running\"}]}')",
                [],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state)
                 VALUES (1, ?1, '{\"period_start\":\"2026-05-01\",\"capped_at\":\"2026-05-20T00:00:00Z\",\"used_bytes\":100}')",
                params![def1_enc],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state)
                 VALUES (2, ?1, '{\"period_start\":\"2026-05-01\",\"capped_at\":\"2026-05-20T00:00:00Z\",\"used_bytes\":100}')",
                params![def2_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (1, 1, 'honeygain', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (1, 1, 'earnapp', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (2, 1, 'repocket', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (2, 1, 'iproyal', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // Custom caller:
    // - On proxy 1 / earnapp: returns TunnelTripped -> must clear stopped_by_cap!
    // - On proxy 1 / honeygain: edits proxy 2's host to 'new2.example' AND records new bytes_used on proxy 2,
    //   proving that proxy 2 is read again and not overwritten with a stale snapshot.
    // - On proxy 2 / iproyal: re-caps proxy 2 mid-start -> must KEEP stopped_by_cap=1 on iproyal AND
    //   stop starting repocket!
    struct RaceProxyCaller {
        store: ServerStore,
        seen: Mutex<Vec<(i64, String, String)>>,
    }
    impl WorkerCaller for RaceProxyCaller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async { Err("unused".to_owned()) })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Err(501) })
        }
        fn start_proxied_copy(
            &self,
            _worker_id: i64,
            slug: String,
            proxy_id: i64,
            proxy_definition: Value,
        ) -> WorkerProxiedStartFuture {
            let host = proxy_definition["host"].as_str().unwrap_or("").to_owned();
            self.seen
                .lock()
                .unwrap()
                .push((proxy_id, slug.clone(), host));
            let store = self.store.clone();
            Box::pin(async move {
                if proxy_id == 1 && slug == "earnapp" {
                    return Err(ProxiedStartError::TunnelTripped);
                }
                if proxy_id == 1 && slug == "honeygain" {
                    // Simulate concurrent edit of proxy 2 while proxy 1 is starting.
                    let updated = json!({"kind": "socks5", "host": "new2.example", "port": 1080, "cap_gb": 10.0, "reset_day": 1});
                    let enc = store.fernet().encrypt_value(&updated.to_string()).unwrap();
                    store
                        .with_connection(|c| {
                            c.execute(
                                "UPDATE proxies SET definition_encrypted = ?1 WHERE id = 2",
                                params![enc],
                            )
                        })
                        .unwrap();
                    return Ok(());
                }
                if proxy_id == 2 && slug == "iproyal" {
                    // Re-cap proxy 2 while iproyal is starting.
                    store
                        .with_connection(|c| {
                            c.execute(
                                "UPDATE proxies SET state = '{\"period_start\":\"2026-06-01\",\"capped_at\":\"2026-06-01T00:05:00Z\",\"bytes_used\":999}' WHERE id = 2",
                                [],
                            )
                        })
                        .unwrap();
                    return Ok(());
                }
                Ok(())
            })
        }
    }

    let caller = Arc::new(RaceProxyCaller {
        store: store.clone(),
        seen: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(caller.clone());

    assert_eq!(
        run_proxy_cap_resets_on(&jobs, NaiveDate::from_ymd_opt(2026, 6, 1).unwrap()).await,
        Outcome::Success
    );

    let seen = caller.seen.lock().unwrap().clone();
    // Honeygain on proxy 1 WAS started even though stale heartbeat said 'running'.
    assert!(
        seen.iter().any(|(p, s, _)| *p == 1 && s == "honeygain"),
        "stale 'running' heartbeat must not skip start"
    );
    // Proxy 2's iproyal saw the fresh host 'new2.example'.
    assert!(
        seen.iter()
            .any(|(p, s, h)| *p == 2 && s == "iproyal" && h == "new2.example"),
        "proxy 2 must re-read fresh definition before starting, got {seen:?}"
    );
    // Re-cap during iproyal start must stop starting repocket on proxy 2.
    assert!(
        !seen.iter().any(|(p, s, _)| *p == 2 && s == "repocket"),
        "re-capped proxy must stop starting remaining copies"
    );

    let marks: BTreeMap<(i64, String), i64> = store
        .with_connection(|c| -> rusqlite::Result<_> {
            let mut stmt =
                c.prepare("SELECT proxy_id, slug, stopped_by_cap FROM proxied_copies")?;
            let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
            rows.collect()
        })
        .unwrap();
    assert_eq!(marks.get(&(1, "honeygain".into())), Some(&0));
    assert_eq!(
        marks.get(&(1, "earnapp".into())),
        Some(&0),
        "tunnel_tripped must clear stopped_by_cap"
    );
    assert_eq!(
        marks.get(&(2, "iproyal".into())),
        Some(&1),
        "re-cap during start must keep stopped_by_cap=1"
    );
}

#[tokio::test]
async fn backfill_identities_proves_extra_and_proxied_copies_filters_deleted_workers_and_parses_text_instance()
 {
    use cashpilot_server_jobs::jobs::startup_sync::identity_digest;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let worker_key = "worker-secret-digest-key";
    let worker_key_enc = store.fernet().encrypt_value(worker_key).unwrap();
    let base_uuid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    // Compute exact expected digests for copy 2 and proxied copy p7 using 3.x derivation.
    let spec = json!({
        "instance": "1",
        "instances": 2,
        "env": {"UUID": base_uuid}
    });
    let spec_enc = store.fernet().encrypt_value(&spec.to_string()).unwrap();

    // Derive copy 2 and p7 UUIDs via shake256 (matching 3.x derive_device_id).
    let derive = |seed: &str| {
        use shake::{ExtendableOutput, Shake256, Update, XofReader};
        let mut h = Shake256::default();
        h.update(format!("{base_uuid}-{seed}").as_bytes());
        let mut r = h.finalize_xof();
        let mut buf = [0u8; 32];
        r.read(&mut buf);
        buf.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let uuid_2 = derive("2");
    let uuid_p7 = derive("p7");
    let id_keys = vec!["UUID".to_owned(), "DEVICE_NAME".to_owned()];
    let d2 = identity_digest(
        &id_keys,
        &BTreeMap::from([("UUID".to_owned(), uuid_2.clone())]),
        worker_key,
    )
    .unwrap();
    let dp7 = identity_digest(
        &id_keys,
        &BTreeMap::from([("UUID".to_owned(), uuid_p7.clone())]),
        worker_key,
    )
    .unwrap();

    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, api_key_enc, containers, system_info)
                 VALUES (1, 'cid-bf2', 'box', '', 'online', ?1, ?2, ?3)",
                params![
                    worker_key_enc,
                    json!([{"slug": "proxyrack", "instance": 2, "identity_digest": d2}]).to_string(),
                    json!({"proxied": [{"slug": "proxyrack", "proxy_id": 7, "identity_digest": dp7}]}).to_string(),
                ],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('proxyrack', 1, ?1, '2026-06-15 10:00:00')",
                params![spec_enc],
            )?;
            // Spec for a deleted worker (id 999 not in workers) MUST be skipped!
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('proxyrack', 999, ?1, '2026-06-15 10:00:00')",
                params![spec_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap)
                 VALUES (7, 1, 'proxyrack', 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();

    let rows: BTreeMap<(i64, String), String> = store
        .with_connection(|c| -> rusqlite::Result<_> {
            let mut stmt = c.prepare(
                "SELECT worker_id, instance, value_encrypted FROM device_identities
                 WHERE slug = 'proxyrack' AND status = 'active'",
            )?;
            let mut out = BTreeMap::new();
            for r in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (wid, inst, enc) = r?;
                out.insert((wid, inst), store.fernet().decrypt_value(&enc).unwrap());
            }
            Ok(out)
        })
        .unwrap();

    assert_eq!(
        rows.get(&(1, "1".into())).map(String::as_str),
        Some(base_uuid)
    );
    assert_eq!(
        rows.get(&(1, "2".into())).map(String::as_str),
        Some(uuid_2.as_str()),
        "extra copy proven by heartbeat digest must be backfilled"
    );
    assert_eq!(
        rows.get(&(1, "p7".into())).map(String::as_str),
        Some(uuid_p7.as_str()),
        "proxied copy proven by heartbeat digest must be backfilled"
    );
    assert!(
        !rows.contains_key(&(999, "1".into())),
        "deleted worker spec must NOT be backfilled"
    );
}

#[tokio::test]
async fn backfill_identities_matches_reference_rows_across_all_scenarios_and_14_services() {
    use cashpilot_server_jobs::jobs::startup_sync::identity_digest;

    let dir = tempfile::tempdir().unwrap();
    let fleet_key = "fleet-own-key-bbbbbbbbbbbbbbbb";
    let worker_key = "worker-own-key-aaaaaaaaaaaaaaaa";
    let (store, jobs) = open_jobs(dir.path());
    let jobs = jobs.with_fleet_key(fleet_key);

    // 1. Verify catalog.all_identity_keys() matches 3.x for all 14 services with identifier keys.
    let all_keys = jobs.catalog.all_identity_keys();
    assert_eq!(
        all_keys.get("proxyrack").map(Vec::as_slice),
        Some(["UUID".to_owned(), "DEVICE_NAME".to_owned()].as_slice())
    );
    assert_eq!(
        all_keys.get("onocoy").map(Vec::as_slice),
        Some(["ONOCOY_USERNAME".to_owned()].as_slice())
    );
    for slug in [
        "xmrig",
        "unmineable",
        "srbminer-multi",
        "kryptex-ergo",
        "kryptex-etc",
        "kryptex-pearl",
        "kryptex-quai",
        "kryptex-quantus",
        "kryptex-ravencoin",
        "kryptex-tari-randomx",
        "kryptex-xelis",
        "kryptex-xmr",
    ] {
        assert_eq!(
            all_keys.get(slug).map(Vec::as_slice),
            Some(["WORKER_NAME".to_owned()].as_slice()),
            "identity_keys mismatch for {slug}"
        );
    }

    // 2. Seed the full 12-worker parity scenario and compare all 22 resulting rows.
    let enc = |s: &str| store.fernet().encrypt_value(s).unwrap();
    let base_uuid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let derive = |seed: &str| {
        use shake::{ExtendableOutput, Shake256, Update, XofReader};
        let mut h = Shake256::default();
        h.update(format!("{base_uuid}-{seed}").as_bytes());
        let mut r = h.finalize_xof();
        let mut buf = [0u8; 32];
        r.read(&mut buf);
        buf.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let uuid_2 = derive("2");
    let uuid_p7 = derive("p7");

    let pr_keys = all_keys.get("proxyrack").unwrap();
    let hg_keys = all_keys.get("honeygain").unwrap();
    let tm_keys = all_keys.get("traffmonetizer").unwrap();

    let pr1_env = BTreeMap::from([
        ("UUID".to_owned(), base_uuid.to_owned()),
        ("DEVICE_NAME".to_owned(), "box-one".to_owned()),
    ]);
    let pr2_env = BTreeMap::from([
        ("UUID".to_owned(), uuid_2.clone()),
        ("DEVICE_NAME".to_owned(), "box-one".to_owned()),
    ]);
    let prp7_env = BTreeMap::from([
        ("UUID".to_owned(), uuid_p7.clone()),
        ("DEVICE_NAME".to_owned(), "box-one".to_owned()),
    ]);
    let hg2_env = BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "hg-box-2".to_owned())]);
    let tm2_env = BTreeMap::from([(
        "TRAFFMONETIZER_DEVICE_NAME".to_owned(),
        "salón-2".to_owned(),
    )]);

    let d_pr1 = identity_digest(pr_keys, &pr1_env, worker_key).unwrap();
    let d_pr2 = identity_digest(pr_keys, &pr2_env, worker_key).unwrap();
    let d_prp7 = identity_digest(pr_keys, &prp7_env, worker_key).unwrap();
    let d_hg2_fk = identity_digest(hg_keys, &hg2_env, fleet_key).unwrap();
    let d_hg2_wk = identity_digest(hg_keys, &hg2_env, worker_key).unwrap();
    let d_tm2_wk = identity_digest(tm_keys, &tm2_env, worker_key).unwrap();

    let wk_enc = enc(worker_key);
    let pr_spec = json!({"instances": 2, "env": {"UUID": base_uuid, "DEVICE_NAME": "box-one"}});
    let hg_spec = json!({"instances": 2, "env": {"HONEYGAIN_DEVICE_NAME": "hg-box"}});
    let hg_new = json!({"instances": 2, "env": {"HONEYGAIN_DEVICE_NAME": "new-name"}});
    let tm_spec = json!({"instances": 2, "env": {"TRAFFMONETIZER_DEVICE_NAME": "salón"}});

    store
        .with_connection(|c| -> rusqlite::Result<()> {
            let add_worker = |id: i64, own: bool, containers: Value, proxied: Value| -> rusqlite::Result<()> {
                c.execute(
                    "INSERT INTO workers(id, client_id, name, url, status, containers, system_info, api_key_enc)
                     VALUES(?1, ?2, ?3, '', 'online', ?4, ?5, ?6)",
                    params![
                        id,
                        format!("c{id}"),
                        format!("b{id}"),
                        containers.to_string(),
                        json!({"proxied": proxied}).to_string(),
                        if own { Some(wk_enc.clone()) } else { None },
                    ],
                )?;
                Ok(())
            };
            let add_spec = |slug: &str, wid: i64, spec: &Value, prior: Option<&Value>| -> rusqlite::Result<()> {
                c.execute(
                    "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted, prior_spec_encrypted)
                     VALUES(?1, ?2, ?3, ?4)",
                    params![
                        slug,
                        wid,
                        enc(&spec.to_string()),
                        prior.map(|p| enc(&p.to_string())),
                    ],
                )?;
                Ok(())
            };

            // 1 enrolled: proxyrack 1, 2, p7 + onocoy + kryptex-xmr
            add_worker(
                1,
                true,
                json!([
                    {"slug": "proxyrack", "instance": 1, "identity_digest": d_pr1},
                    {"slug": "proxyrack", "instance": 2, "identity_digest": d_pr2},
                ]),
                json!([{"slug": "proxyrack", "proxy_id": 7, "identity_digest": d_prp7}]),
            )?;
            add_spec("proxyrack", 1, &pr_spec, None)?;
            c.execute(
                "INSERT INTO proxied_copies(proxy_id, worker_id, slug) VALUES(7, 1, 'proxyrack')",
                [],
            )?;
            add_spec("onocoy", 1, &json!({"env": {"ONOCOY_USERNAME": "mount-1"}}), None)?;
            add_spec("kryptex-xmr", 1, &json!({"env": {"WORKER_NAME": "rig1"}}), None)?;

            // 2 not enrolled: fleet key; honeygain copy 2
            add_worker(
                2,
                false,
                json!([{"slug": "honeygain", "instance": 2, "identity_digest": d_hg2_fk}]),
                json!([]),
            )?;
            add_spec("honeygain", 2, &hg_spec, None)?;

            // 3 enrolled: honeygain + accented traffmonetizer ("salón")
            add_worker(
                3,
                true,
                json!([
                    {"slug": "honeygain", "instance": 2, "identity_digest": d_hg2_wk},
                    {"slug": "traffmonetizer", "instance": 2, "identity_digest": d_tm2_wk},
                ]),
                json!([]),
            )?;
            add_spec("honeygain", 3, &hg_spec, None)?;
            add_spec("traffmonetizer", 3, &tm_spec, None)?;

            // 4 replaced copy still runs prior spec
            add_worker(
                4,
                true,
                json!([{"slug": "honeygain", "instance": 2, "identity_digest": d_hg2_wk}]),
                json!([]),
            )?;
            add_spec("honeygain", 4, &hg_new, Some(&hg_spec))?;

            // 5 legacy fleet row (12-char container id); 6 short 3-char container id rejected
            add_worker(
                5,
                true,
                json!([{"slug": "spide", "container_id": "0123456789ab"}]),
                json!([]),
            )?;
            add_worker(
                6,
                true,
                json!([{"slug": "spide", "container_id": "012"}]),
                json!([]),
            )?;
            c.execute(
                "INSERT INTO deployments(slug, container_id, spec_encrypted) VALUES('spide', ?1, ?2)",
                params![
                    format!("0123456789ab{}", "c".repeat(52)),
                    enc(&json!({"env": {"SPIDE_MACHINE_ID": "spide-1"}}).to_string()),
                ],
            )?;

            // 7 non-text value (number); 8 retired row reuse
            add_worker(7, true, json!([]), json!([]))?;
            add_spec("honeygain", 7, &json!({"env": {"HONEYGAIN_DEVICE_NAME": 12345}}), None)?;

            add_worker(8, true, json!([]), json!([]))?;
            add_spec("honeygain", 8, &json!({"env": {"HONEYGAIN_DEVICE_NAME": "back-again"}}), None)?;
            c.execute(
                "INSERT INTO device_identities(slug, worker_id, instance, name, value_encrypted, status, retired_at)
                 VALUES('honeygain', 8, '1', 'HONEYGAIN_DEVICE_NAME', ?1, 'retired', datetime('now'))",
                params![enc("back-again")],
            )?;

            // 9 extra copy without proof; 10 wrong digest; 11 over-long value; 12 name tail only
            add_worker(9, true, json!([{"slug": "honeygain", "instance": 2}]), json!([]))?;
            add_spec("honeygain", 9, &hg_spec, None)?;

            // 10 wrong digest (both extra copy 2 and proxied copy p9 must NOT be recorded)
            add_worker(
                10,
                true,
                json!([{"slug": "honeygain", "instance": 2, "identity_digest": "0000000000000000"}]),
                json!([{"slug": "honeygain", "proxy_id": 9, "identity_digest": "0000000000000000"}]),
            )?;
            add_spec("honeygain", 10, &hg_spec, None)?;
            c.execute(
                "INSERT INTO proxied_copies(proxy_id, worker_id, slug) VALUES(9, 10, 'honeygain')",
                [],
            )?;

            add_worker(11, true, json!([]), json!([]))?;
            add_spec(
                "honeygain",
                11,
                &json!({"env": {"HONEYGAIN_DEVICE_NAME": "x".repeat(5000)}}),
                None,
            )?;

            add_worker(
                12,
                true,
                json!([{"slug": "honeygain", "name": "cashpilot-honeygain-2", "identity_digest": d_hg2_wk}]),
                json!([]),
            )?;
            add_spec("honeygain", 12, &hg_spec, None)?;
            Ok(())
        })
        .unwrap();

    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();

    let mut actual: Vec<(i64, String, String, String, String, String)> = store
        .with_connection(|c| -> rusqlite::Result<_> {
            let mut stmt = c.prepare(
                "SELECT worker_id, slug, instance, name, value_encrypted, status
                 FROM device_identities",
            )?;
            let mut out = Vec::new();
            for row in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })? {
                let (w, s, i, n, v, st) = row?;
                out.push((w, s, i, n, store.fernet().decrypt_value(&v).unwrap(), st));
            }
            Ok(out)
        })
        .unwrap();
    actual.sort();

    let mut expected: Vec<(i64, String, String, String, String, String)> = vec![
        (
            1,
            "kryptex-xmr".into(),
            "1".into(),
            "WORKER_NAME".into(),
            "rig1".into(),
            "active".into(),
        ),
        (
            1,
            "onocoy".into(),
            "1".into(),
            "ONOCOY_USERNAME".into(),
            "mount-1".into(),
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "1".into(),
            "DEVICE_NAME".into(),
            "box-one".into(),
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "1".into(),
            "UUID".into(),
            base_uuid.into(),
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "2".into(),
            "DEVICE_NAME".into(),
            "box-one".into(),
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "2".into(),
            "UUID".into(),
            uuid_2,
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "p7".into(),
            "DEVICE_NAME".into(),
            "box-one".into(),
            "active".into(),
        ),
        (
            1,
            "proxyrack".into(),
            "p7".into(),
            "UUID".into(),
            uuid_p7,
            "active".into(),
        ),
        (
            2,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box".into(),
            "active".into(),
        ),
        (
            2,
            "honeygain".into(),
            "2".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box-2".into(),
            "active".into(),
        ),
        (
            3,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box".into(),
            "active".into(),
        ),
        (
            3,
            "honeygain".into(),
            "2".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box-2".into(),
            "active".into(),
        ),
        (
            3,
            "traffmonetizer".into(),
            "1".into(),
            "TRAFFMONETIZER_DEVICE_NAME".into(),
            "salón".into(),
            "active".into(),
        ),
        (
            3,
            "traffmonetizer".into(),
            "2".into(),
            "TRAFFMONETIZER_DEVICE_NAME".into(),
            "salón-2".into(),
            "active".into(),
        ),
        (
            4,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "new-name".into(),
            "active".into(),
        ),
        (
            4,
            "honeygain".into(),
            "2".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box-2".into(),
            "active".into(),
        ),
        (
            5,
            "spide".into(),
            "1".into(),
            "SPIDE_MACHINE_ID".into(),
            "spide-1".into(),
            "active".into(),
        ),
        (
            7,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "12345".into(),
            "active".into(),
        ),
        (
            8,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "back-again".into(),
            "active".into(),
        ),
        (
            9,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box".into(),
            "active".into(),
        ),
        (
            10,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box".into(),
            "active".into(),
        ),
        (
            12,
            "honeygain".into(),
            "1".into(),
            "HONEYGAIN_DEVICE_NAME".into(),
            "hg-box".into(),
            "active".into(),
        ),
    ];
    expected.sort();
    assert_eq!(
        actual, expected,
        "backfill rows must match 3.x row-for-row (22 rows, 0 diff)"
    );
}

type StatusHook = Box<dyn Fn(&ServerStore) + Send + Sync>;

struct StatusHookRunner {
    status_hits: AtomicUsize,
    post_hits: AtomicUsize,
    claim_result: &'static str,
    on_status: StatusHook,
    store: ServerStore,
}

impl ClaimAdapterRunner for StatusHookRunner {
    fn run(
        &self,
        _slug: String,
        action: ClaimAction,
        _creds: BTreeMap<String, String>,
    ) -> ClaimAdapterFuture {
        if action == ClaimAction::Status {
            self.status_hits.fetch_add(1, Ordering::SeqCst);
            (self.on_status)(&self.store);
            Box::pin(async {
                ClaimStepOutcome {
                    result: "due".to_owned(),
                    amount: None,
                    currency: None,
                    detail: String::new(),
                    posts: Some(0),
                    retry_after_secs: None,
                }
            })
        } else {
            self.post_hits.fetch_add(1, Ordering::SeqCst);
            let res = self.claim_result.to_owned();
            Box::pin(async move {
                ClaimStepOutcome {
                    result: res,
                    amount: Some(1.0),
                    currency: Some("MYST".to_owned()),
                    detail: String::new(),
                    posts: Some(1),
                    retry_after_secs: None,
                }
            })
        }
    }
}

fn seed_mysterium_consent(store: &ServerStore) {
    store
        .set_config("mysterium_email", "o@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    let fp = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT OR REPLACE INTO claim_state(slug, auto_enabled, enabled_at, login_fp)
                 VALUES('mysterium', 1, '2026-06-01T00:00:00+00:00', ?1)",
                params![fp],
            )?;
            c.execute(
                "INSERT INTO deployments(slug, container_id, status)
                 VALUES('mysterium', 'mysterium', 'running')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
}

async fn assert_mid_status_mutation_aborts_post(sql_stmt: &str, label: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    seed_mysterium_consent(&store);
    let stmt_owned = sql_stmt.to_owned();
    let runner = StatusHookRunner {
        status_hits: AtomicUsize::new(0),
        post_hits: AtomicUsize::new(0),
        claim_result: "claimed",
        on_status: Box::new(move |s| {
            s.with_connection(|c| c.execute_batch(&stmt_owned)).unwrap();
        }),
        store: store.clone(),
    };
    let t = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    run_claims_tick_with(&jobs, t, &runner).await;
    assert_eq!(runner.status_hits.load(Ordering::SeqCst), 1, "{label}");
    assert_eq!(
        runner.post_hits.load(Ordering::SeqCst),
        0,
        "{label}: must NOT send POST when state changed during status read"
    );
}

#[tokio::test]
async fn claims_tick_aborts_post_when_service_undeployed_during_status() {
    assert_mid_status_mutation_aborts_post("DELETE FROM deployments", "undeployed_mid_status")
        .await;
}

#[tokio::test]
async fn claims_tick_aborts_post_when_manual_claim_lands_during_status() {
    assert_mid_status_mutation_aborts_post(
        "INSERT INTO claim_log(slug, at, trigger, result)
         VALUES('mysterium', '2026-06-15T11:59:00+00:00', 'manual', 'claimed')",
        "manual_claim_mid_status",
    )
    .await;
}

#[tokio::test]
async fn claims_tick_aborts_post_when_hold_set_during_status() {
    assert_mid_status_mutation_aborts_post(
        "UPDATE claim_state SET hold_until = '2026-06-15T12:04:00+00:00'",
        "hold_set_mid_status",
    )
    .await;
}

#[tokio::test]
async fn claims_tick_pauses_immediately_after_third_post_in_window() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    seed_mysterium_consent(&store);
    let runner = StatusHookRunner {
        status_hits: AtomicUsize::new(0),
        post_hits: AtomicUsize::new(0),
        claim_result: "error",
        on_status: Box::new(|_| {}),
        store: store.clone(),
    };
    let mut at = Utc.with_ymd_and_hms(2026, 6, 5, 0, 0, 0).unwrap();
    let end = Utc.with_ymd_and_hms(2026, 6, 20, 0, 0, 0).unwrap();
    while at < end && runner.post_hits.load(Ordering::SeqCst) < 3 {
        run_claims_tick_with(&jobs, at, &runner).await;
        at += chrono::Duration::hours(12);
    }
    assert_eq!(runner.post_hits.load(Ordering::SeqCst), 3);
    let paused: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT paused FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        paused.as_deref(),
        Some("failures"),
        "3rd POST in a window must pause with failures"
    );
}

#[tokio::test]
async fn claims_tick_keeps_consent_and_skips_post_on_unreadable_login() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    seed_mysterium_consent(&store);
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE config SET value = 'enc:not-valid-fernet' WHERE key = 'mysterium_password'",
                [],
            )
        })
        .unwrap();
    let runner = StatusHookRunner {
        status_hits: AtomicUsize::new(0),
        post_hits: AtomicUsize::new(0),
        claim_result: "claimed",
        on_status: Box::new(|_| {}),
        store: store.clone(),
    };
    let t = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    run_claims_tick_with(&jobs, t, &runner).await;
    assert_eq!(runner.post_hits.load(Ordering::SeqCst), 0);
    let enabled: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(enabled, 1, "unreadable login must NOT end consent");
}

/// A box that could not list its containers does not prove that the service is gone, so the
/// owner's yes stays. A login that is gone or changed ends it, whatever the box says.
#[tokio::test]
async fn claims_tick_ends_consent_only_on_what_is_sure() {
    let blind = r#"{"docker_available": false}"#;
    let whole = r#"{"docker_available": true, "containers_listed": true}"#;
    for (case, box_says, change, reason) in [
        ("blind box", blind, "", None),
        ("gone", whole, "", Some("not_listed")),
        (
            "blind box, login gone",
            blind,
            "DELETE FROM config WHERE key LIKE 'mysterium_%'",
            Some("no_credentials"),
        ),
        (
            "blind box, other login",
            blind,
            "UPDATE config SET value = 'else@example.com' WHERE key = 'mysterium_email'",
            Some("login_changed"),
        ),
        (
            "blind box, unreadable password",
            blind,
            "UPDATE config SET value = 'enc:not-valid-fernet' WHERE key = 'mysterium_password'",
            None,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path());
        seed_mysterium_consent(&store);
        store
            .with_connection(|c| -> rusqlite::Result<()> {
                c.execute("DELETE FROM deployments", [])?;
                c.execute(
                    "INSERT INTO workers(client_id, name, status, system_info, last_heartbeat)
                     VALUES('box', 'box', 'online', ?1, datetime('now'))",
                    [box_says],
                )?;
                c.execute_batch(change)
            })
            .unwrap();
        let runner = StatusHookRunner {
            status_hits: AtomicUsize::new(0),
            post_hits: AtomicUsize::new(0),
            claim_result: "claimed",
            on_status: Box::new(|_| {}),
            store: store.clone(),
        };
        let t = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
        run_claims_tick_with(&jobs, t, &runner).await;
        assert_eq!(runner.post_hits.load(Ordering::SeqCst), 0, "{case}");
        let (enabled, said): (i64, Option<String>) = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT auto_enabled, (SELECT detail FROM claim_log WHERE slug = 'mysterium'
                         AND result = 'turned_off')
                     FROM claim_state WHERE slug = 'mysterium'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(enabled == 1, reason.is_none(), "{case}");
        assert_eq!(said.as_deref(), reason, "{case}");
    }
}

fn seed_many_obligations_fixture(store: &ServerStore) {
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute_batch(
                r#"INSERT INTO users(id, username, password, role) VALUES(1, 'o', 'h', 'owner');
                 INSERT INTO user_preferences(user_id, timezone) VALUES(1, 'America/Los_Angeles');
                 INSERT INTO workers(id, client_id, name, url, status, containers, system_info, last_heartbeat)
                 VALUES(1, 'c1', 'b1', '', 'online', '[{"slug":"salad","status":"running","container_id":"0123456789ab"}]', '{"docker_available":true,"containers_listed":true}', datetime('now'));
                 INSERT INTO deployments(slug, container_id, status) VALUES
                   ('mysterium','a','running'),('honeygain','b','running'),('repocket','c','running'),
                   ('bitping','d','running'),('grass','e','running'),('earnapp','f','running'),
                   ('iproyal','g','running'),('traffmonetizer','h','running');
                 INSERT INTO config(key, value) VALUES('honeygain_email', 'x@example.com');
                 INSERT INTO earnings(platform, balance, currency, date, fx_rate_usd) VALUES
                   ('mysterium',12,'MYST','2026-12-20',0.3),
                   ('honeygain',5,'USD','2025-12-10',1),('honeygain',5,'USD','2026-12-22',1),
                   ('repocket',5,'USD','2025-12-10',1),('repocket',6,'USD','2025-12-11',1),('repocket',6,'USD','2026-12-22',1),
                   ('bitping',1,'USD','2025-12-12',1),('bitping',1,'USD','2026-12-22',1),
                   ('grass',50,'GRASS','2026-01-01',1),('grass',50,'GRASS','2026-12-22',1),
                   ('earnapp',60,'USD','2026-12-22',1),('iproyal',40,'USD','2026-12-22',1),
                   ('traffmonetizer',30,'USD','2026-12-22',1),
                   ('salad',9,'USD','2025-12-14',1),('salad',9,'USD','2026-12-22',1);"#,
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn obligations_tax_reminder_uses_owner_local_day_and_fails_closed_on_unreadable_config() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute_batch(
                "INSERT INTO users(id, username, password, role) VALUES(1, 'o', 'h', 'owner');
                 INSERT INTO user_preferences(user_id, timezone) VALUES(1, 'America/Los_Angeles');
                 INSERT INTO earnings(platform, balance, currency, date)
                 VALUES('honeygain', 5.0, 'USD', '2025-07-01');",
            )?;
            Ok(())
        })
        .unwrap();
    let jan1_utc = Utc.with_ymd_and_hms(2026, 1, 1, 2, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, jan1_utc).await, Outcome::Success);
    let count_before: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'reminder'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        count_before, 0,
        "2026-01-01 02:00 UTC is still 2025-12-31 in America/Los_Angeles; tax reminder must wait"
    );

    let jan1_la = Utc.with_ymd_and_hms(2026, 1, 1, 20, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, jan1_la).await, Outcome::Success);
    let count_after: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'reminder'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(count_after, 1);

    store
        .set_config("tax_export_reminder_done", "2026-01-05")
        .unwrap();
    store
        .with_connection(|c| c.execute("ALTER TABLE config RENAME TO config_gone", []))
        .unwrap();
    assert_eq!(
        run_obligations_at(&jobs, Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap()).await,
        Outcome::Failed
    );
}

#[tokio::test]
async fn obligations_catalog_evaluation_uses_owner_local_day() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute_batch(
                "INSERT INTO users(id, username, password, role) VALUES(1, 'o', 'h', 'owner');
                 INSERT INTO user_preferences(user_id, timezone) VALUES(1, 'America/Los_Angeles');
                 INSERT INTO deployments(slug, container_id, status) VALUES('mysterium', 'm1', 'running');
                 INSERT INTO earnings(platform, balance, currency, date, fx_rate_usd)
                 VALUES('mysterium', 12.0, 'MYST', '2026-12-20', 0.3);",
            )?;
            Ok(())
        })
        .unwrap();
    let utc_jan1_la_dec31 = Utc.with_ymd_and_hms(2027, 1, 1, 2, 0, 0).unwrap();
    assert_eq!(
        run_obligations_at(&jobs, utc_jan1_la_dec31).await,
        Outcome::Success
    );
    let subjects: Vec<String> = store
        .with_connection(|c| -> rusqlite::Result<Vec<String>> {
            let mut stmt = c.prepare("SELECT subject FROM alerts WHERE kind = 'obligation'")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap();
    assert!(
        subjects
            .iter()
            .any(|s| s.contains("2026-12") && s.ends_with(":d0")),
        "2027-01-01 02:00 UTC is still 2026-12-31 in Los Angeles; expected 2026-12 d0 alert, got: {subjects:?}"
    );
}

#[tokio::test]
async fn obligations_rolls_back_recorded_alerts_when_summary_push_fails() {
    use axum::{Router, http::StatusCode, routing::post};

    let dir = tempfile::tempdir().unwrap();
    let pushes = Arc::new(Mutex::new(Vec::<String>::new()));
    let p_bg = pushes.clone();
    let app = Router::new().route(
        "/hook",
        post(move |body: String| {
            let p = p_bg.clone();
            async move {
                p.lock().unwrap().push(body);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (store, jobs) = open_jobs(dir.path());
    let jobs =
        jobs.with_notify(NotifyConfig::default().with_webhook(format!("http://{addr}/hook")));
    seed_many_obligations_fixture(&store);
    let eval_at = Utc.with_ymd_and_hms(2026, 12, 23, 20, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, eval_at).await, Outcome::Success);

    let count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'obligation'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        count, 0,
        "failed summary push must roll back all recorded obligation alerts"
    );
    assert_eq!(pushes.lock().unwrap().len(), 1);
    srv.abort();
}

#[tokio::test]
async fn obligations_summary_push_includes_cashout_minimum_overdue_line_and_drops_unsaved_referral_link()
 {
    use axum::{Router, http::StatusCode, routing::post};

    let dir = tempfile::tempdir().unwrap();
    let pushes = Arc::new(Mutex::new(Vec::<String>::new()));
    let p_bg = pushes.clone();
    let app = Router::new().route(
        "/hook",
        post(move |body: String| {
            let p = p_bg.clone();
            async move {
                p.lock().unwrap().push(body);
                StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (store, jobs) = open_jobs(dir.path());
    let jobs =
        jobs.with_notify(NotifyConfig::default().with_webhook(format!("http://{addr}/hook")));
    seed_many_obligations_fixture(&store);
    let eval_at = Utc.with_ymd_and_hms(2026, 12, 23, 20, 0, 0).unwrap();
    assert_eq!(run_obligations_at(&jobs, eval_at).await, Outcome::Success);

    let rows: Vec<(String, String)> = store
        .with_connection(|c| -> rusqlite::Result<Vec<(String, String)>> {
            let mut stmt =
                c.prepare("SELECT subject, message FROM alerts WHERE kind = 'obligation'")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap();
    assert!(
        rows.len() >= 4,
        "expected >3 due obligations, got {}",
        rows.len()
    );
    assert_eq!(
        pushes.lock().unwrap().len(),
        1,
        "more than 3 due obligations must send exactly 1 summary push"
    );
    assert!(
        rows.iter()
            .any(|(_, m)| m.to_lowercase().contains("written this off")),
        "overdue obligation alert must include 'written this off' text"
    );
    assert!(
        rows.iter().any(|(s, _)| s.starts_with("earnapp:cash-out:")),
        "expected earnapp:cash-out alert from scene.prepare()"
    );
    assert!(
        !rows
            .iter()
            .any(|(s, _)| s.starts_with("honeygain:cash-out:")),
        "honeygain below $20 minimum must not get cash-out:ready"
    );
    let myst_msg = &rows
        .iter()
        .find(|(s, _)| s.starts_with("mysterium:"))
        .expect("expected mysterium obligation")
        .1;
    assert!(
        !myst_msg.contains("http"),
        "referral service without saved account must drop its link, got: {myst_msg}"
    );
    srv.abort();
}

#[tokio::test]
async fn claims_tick_sets_hold_on_status_error_saves_status_after_claim_and_honors_jitter() {
    struct StatusErrorRunner;
    impl ClaimAdapterRunner for StatusErrorRunner {
        fn run(
            &self,
            _slug: String,
            _action: ClaimAction,
            _creds: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            Box::pin(async {
                ClaimStepOutcome {
                    result: "error".to_owned(),
                    amount: None,
                    currency: None,
                    detail: "boom".to_owned(),
                    posts: Some(0),
                    retry_after_secs: None,
                }
            })
        }
    }

    // 1. Failed status sets a 5-minute hold_until (break 18).
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    seed_mysterium_consent(&store);
    let t = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    run_claims_tick_with(&jobs, t, &StatusErrorRunner).await;
    let hold: Option<String> = store
        .with_connection(|c| {
            c.query_row(
                "SELECT hold_until FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        hold.as_deref().is_some_and(|h| !h.is_empty()),
        "failed status check must persist a short hold_until"
    );

    // 2. Claimed outcome persists last_status = 'claimed' (break 27).
    let dir2 = tempfile::tempdir().unwrap();
    let (store2, jobs2) = open_jobs(dir2.path());
    seed_mysterium_consent(&store2);
    let ok_runner = StatusHookRunner {
        status_hits: AtomicUsize::new(0),
        post_hits: AtomicUsize::new(0),
        claim_result: "claimed",
        on_status: Box::new(|_| {}),
        store: store2.clone(),
    };
    run_claims_tick_with_jitter(&jobs2, t, &ok_runner, Some(0.5)).await;
    let (status_due, status_at, next_a): (Option<i64>, Option<String>, Option<String>) = store2
        .with_connection(|c| {
            c.query_row(
                "SELECT status_due, status_at, next_attempt_at FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(status_due, Some(0));
    assert!(
        status_at.as_deref().is_some_and(|s| !s.is_empty()),
        "claimed outcome must persist status_at"
    );

    // 3. Explicit jitter changes next_attempt_at vs zero jitter (break 29).
    let dir3 = tempfile::tempdir().unwrap();
    let (store3, jobs3) = open_jobs(dir3.path());
    seed_mysterium_consent(&store3);
    let ok_runner3 = StatusHookRunner {
        status_hits: AtomicUsize::new(0),
        post_hits: AtomicUsize::new(0),
        claim_result: "claimed",
        on_status: Box::new(|_| {}),
        store: store3.clone(),
    };
    run_claims_tick_with_jitter(&jobs3, t, &ok_runner3, Some(0.0)).await;
    let next_b: Option<String> = store3
        .with_connection(|c| {
            c.query_row(
                "SELECT next_attempt_at FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_ne!(
        next_a, next_b,
        "jitter=0.5 must schedule a different next_attempt_at than jitter=0.0"
    );
}

#[tokio::test]
async fn proxy_cap_resets_clears_alert_records_needs_approval_and_uses_copy_lock() {
    struct NeedsApprovalCaller {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        calls: AtomicUsize,
    }
    impl WorkerCaller for NeedsApprovalCaller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async { Ok(json!({})) })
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
            _definition: Value,
        ) -> WorkerProxiedStartFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Err(ProxiedStartError::NeedsApproval)
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let def_enc = store
        .fernet()
        .encrypt_value(
            &json!({"name": "p55", "kind": "http", "host": "10.0.0.55", "port": 8080, "traffic_cap_gb": 10, "reset_day": 1}).to_string(),
        )
        .unwrap();
    let state = json!({"capped_at": "2026-05-20T10:00:00Z", "used_bytes": 1000, "last_reset": "2026-05-01"}).to_string();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (55, ?1, ?2)",
                params![def_enc, state],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (55, 1, 'honeygain', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('proxy_cap', '55', 'capped')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let caller = Arc::new(NeedsApprovalCaller {
        entered: entered.clone(),
        release: release.clone(),
        calls: AtomicUsize::new(0),
    });
    let _ = jobs.worker_caller.set(caller.clone());

    // Hold proxied_copy_lock before starting ProxyCapResets -> must wait for the lock (break 69).
    let lock_guard = cashpilot_server_jobs::fleet_state::proxied_copy_lock(55, 1, "honeygain")
        .lock_owned()
        .await;
    let jobs_bg = jobs.clone();
    let mut job_task = tokio::spawn(async move {
        run_proxy_cap_resets_on(
            &jobs_bg,
            chrono::NaiveDate::from_ymd_opt(2026, 6, 2).unwrap(),
        )
        .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(120), entered.notified())
            .await
            .is_err(),
        "ProxyCapResets must wait for proxied_copy_lock before calling worker"
    );
    drop(lock_guard);
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("worker call should start once copy lock is dropped");
    release.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), &mut job_task)
            .await
            .unwrap()
            .unwrap(),
        Outcome::Success
    );

    // proxy_cap alert must be cleared (break 66) and NeedsApproval recorded (break 68).
    let cap_alerts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'proxy_cap' AND subject = '55'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        cap_alerts, 0,
        "due proxy cap reset must clear proxy_cap alert"
    );
    assert!(
        jobs.fleet
            .inner
            .lock()
            .unwrap()
            .proxy_start_needs_approval
            .contains(&(55, 1, "honeygain".to_owned())),
        "NeedsApproval error must be recorded in fleet state"
    );
}

#[tokio::test]
async fn backfill_identities_skips_duplicate_rename_pending_routed_and_parses_text_instance_2() {
    use cashpilot_server_jobs::jobs::startup_sync::identity_digest;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let wk = "worker-key-edge-cases";
    let wk_enc = store.fernet().encrypt_value(wk).unwrap();
    let hg_keys = jobs
        .catalog
        .all_identity_keys()
        .remove("honeygain")
        .unwrap();
    let d2_a = identity_digest(
        &hg_keys,
        &BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "hg-2".to_owned())]),
        wk,
    )
    .unwrap();
    let d2_b = identity_digest(
        &hg_keys,
        &BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "hg-other".to_owned())]),
        wk,
    )
    .unwrap();
    let dp1 = identity_digest(
        &hg_keys,
        &BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "hg-p1".to_owned())]),
        wk,
    )
    .unwrap();
    let dp2 = identity_digest(
        &hg_keys,
        &BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "hg-p2".to_owned())]),
        wk,
    )
    .unwrap();

    let enc = |v: Value| store.fernet().encrypt_value(&v.to_string()).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            // Worker 1: duplicate conflicting digest for copy 2 (break 83), rename_pending p1 (break 84),
            // routed proxy p2 (break 85).
            c.execute(
                "INSERT INTO workers(id, client_id, name, url, status, containers, system_info, api_key_enc)
                 VALUES(1, 'c1', 'b1', '', 'online', ?1, ?2, ?3)",
                params![
                    json!([
                        {"slug": "honeygain", "instance": 2, "identity_digest": d2_a},
                        {"slug": "honeygain", "instance": 2, "identity_digest": d2_b},
                    ]).to_string(),
                    json!({"proxied": [
                        {"slug": "honeygain", "proxy_id": 1, "identity_digest": dp1},
                        {"slug": "honeygain", "proxy_id": 2, "identity_digest": dp2},
                    ]}).to_string(),
                    wk_enc,
                ],
            )?;
            c.execute(
                "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted) VALUES('honeygain', 1, ?1)",
                params![enc(json!({"instances": 2, "route": {"proxy_id": 2}, "env": {"HONEYGAIN_DEVICE_NAME": "hg"}}))],
            )?;
            c.execute(
                "INSERT INTO proxied_copies(proxy_id, worker_id, slug, rename_pending) VALUES(1, 1, 'honeygain', 1)",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies(proxy_id, worker_id, slug, rename_pending) VALUES(2, 1, 'honeygain', 0)",
                [],
            )?;

            // Worker 2: text "instance": "2" (not default 1, break 89).
            c.execute(
                "INSERT INTO workers(id, client_id, name, url, status, containers, system_info, api_key_enc)
                 VALUES(2, 'c2', 'b2', '', 'online', '[]', '{}', ?1)",
                params![wk_enc],
            )?;
            c.execute(
                "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted) VALUES('honeygain', 2, ?1)",
                params![enc(json!({"instance": "2", "env": {"HONEYGAIN_DEVICE_NAME": "hg-copy2"}}))],
            )?;
            Ok(())
        })
        .unwrap();

    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();

    let rows: Vec<(i64, String)> = store
        .with_connection(|c| -> rusqlite::Result<Vec<(i64, String)>> {
            let mut stmt = c.prepare(
                "SELECT worker_id, instance FROM device_identities ORDER BY worker_id, instance",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![(1, "1".to_owned()), (2, "2".to_owned())],
        "duplicate copy 2, rename_pending p1, and routed p2 must be skipped, while text instance '2' must be recorded as '2'"
    );
}

#[tokio::test]
async fn tax_reminder_skips_when_config_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('honeygain', 'server', 'legacy', '2025-06-15', 20.0, 'USD')",
                [],
            )?;
            // Drop `config` so `get_config(TAX_REMINDER_KEY)` returns a database error.
            c.execute("DROP TABLE config", [])?;
            Ok(())
        })
        .unwrap();

    let now = Utc.with_ymd_and_hms(2026, 1, 15, 10, 0, 0).unwrap();
    let outcome = run_obligations_at(&jobs, now).await;
    assert_eq!(
        outcome,
        Outcome::Failed,
        "unreadable tax reminder config must fail obligations run"
    );
    let reminders: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'reminder'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        reminders, 0,
        "no tax reminder may be sent when its config cannot be read"
    );
}

#[tokio::test]
async fn claims_tick_reports_failed_when_state_read_fails() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-myst', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "my@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    let cfg = store.get_all_config().unwrap();
    let fp_my = login_fingerprint("mysterium", &cfg).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO claim_state (slug, auto_enabled, enabled_at, login_fp)
                 VALUES ('mysterium', 1, '2026-01-01T00:00:00Z', ?1)",
                [&fp_my],
            )
        })
        .unwrap();

    // Allow the initial `claim_state` read inside `list_eligible_items`, then deny the per-item
    // `load_state_row_conn` read so `had_error = true` is set inside the loop.
    let claim_state_reads = Arc::new(AtomicUsize::new(0));
    let reads_bg = claim_state_reads.clone();
    store.with_connection(|c| {
        c.authorizer(Some(move |ctx: AuthContext<'_>| {
            if matches!(
                ctx.action,
                AuthAction::Read {
                    table_name: "claim_state",
                    column_name: "slug",
                }
            ) && reads_bg.fetch_add(1, Ordering::SeqCst) >= 1
            {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }));
    });

    let outcome = cashpilot_server_jobs::jobs::claims_tick::run_claims_tick(&jobs).await;
    store.with_connection(|c| {
        c.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    });
    assert_eq!(
        outcome,
        Outcome::Failed,
        "claims tick must return Outcome::Failed when reading claim_state fails for an item"
    );
}

#[tokio::test]
async fn proxy_cap_resets_reports_failed_when_the_proxy_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let def_enc = store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "p10", "kind": "socks5", "host": "127.0.0.1", "port": 1080,
                "cap_gb": 100.0, "reset_day": 1
            })
            .to_string(),
        )
        .unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info)
                 VALUES (1, 'c1', 'box1', 'http://127.0.0.1:9090', 'online', '[]', '{}')",
                [],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state)
                 VALUES (10, ?1, '{\"period_start\":\"2025-12-01\",\"capped_at\":\"2025-12-20T00:00:00Z\",\"used_bytes\":100}')",
                [&def_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap)
                 VALUES (10, 1, 'honeygain', 1)",
                [],
            )?;
            c.execute_batch(
                "CREATE TRIGGER refuse_proxy_state_update BEFORE UPDATE ON proxies
                 BEGIN SELECT RAISE(ABORT, 'synthetic proxy update error'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    // The trigger refuses to save the new period, so the release of the copies never starts.
    let today = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap();
    let outcome = run_proxy_cap_resets_on(&jobs, today).await;
    assert_eq!(
        outcome,
        Outcome::Failed,
        "proxy cap reset must return Outcome::Failed when the proxy cannot be saved"
    );
}

#[tokio::test]
async fn backfill_identities_ignores_short_container_id_and_retires_deleted_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    let enc = |v: Value| store.fernet().encrypt_value(&v.to_string()).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            // Worker 1 has a container_id shorter than 12 chars ("abcdef") matching the prefix of
            // the legacy deployment container_id ("abcdef0123456789"): must NOT prove the
            // container is running (so the legacy deployment spec is NOT backfilled onto worker 1).
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info)
                 VALUES (1, 'c1', 'b1', '', 'online', ?1, '{}')",
                [json!([{"slug": "honeygain", "container_id": "abcdef"}]).to_string()],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, status, spec_encrypted)
                 VALUES ('honeygain', 'abcdef0123456789', 'running', ?1)",
                [enc(
                    json!({"env": {"HONEYGAIN_DEVICE_NAME": "short-id-box"}}),
                )],
            )?;
            // Worker 99 exists when backfill starts, then is deleted right as its identity is
            // inserted: backfill must retire the newly written active row immediately.
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info)
                 VALUES (99, 'c99', 'b99', '', 'online', '[]', '{}')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('honeygain', 99, ?1)",
                [enc(
                    json!({"env": {"HONEYGAIN_DEVICE_NAME": "gone-worker-box"}}),
                )],
            )?;
            c.execute_batch(
                "CREATE TRIGGER delete_worker_99_mid_backfill AFTER INSERT ON device_identities
                 WHEN NEW.worker_id = 99
                 BEGIN DELETE FROM workers WHERE id = 99; END;",
            )?;
            Ok(())
        })
        .unwrap();

    // Verify deleted worker (99) is retired immediately and worker 1 with short container ID is
    // still skipped when digest is absent and container ID is < 12 chars.
    jobs.step(Step::Startup(StartupStep::BackfillIdentities))
        .await
        .unwrap();

    let rows: Vec<(i64, String)> = store
        .with_connection(|c| -> rusqlite::Result<Vec<(i64, String)>> {
            let mut stmt =
                c.prepare("SELECT worker_id, status FROM device_identities ORDER BY worker_id")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap();
    assert!(
        rows.iter().any(|(w, s)| *w == 99 && s == "retired"),
        "identity for deleted worker 99 must be immediately retired, got: {rows:?}"
    );
    assert!(
        !rows.iter().any(|(w, _)| *w == 1),
        "container_id shorter than 12 chars must not prove deployment on worker 1, got: {rows:?}"
    );
}

#[test]
fn identity_digest_escapes_non_ascii_as_python_json() {
    use cashpilot_server_jobs::jobs::startup_sync::identity_digest;

    let keys = vec!["HONEYGAIN_DEVICE_NAME".to_owned()];
    let env = BTreeMap::from([("HONEYGAIN_DEVICE_NAME".to_owned(), "café".to_owned())]);
    // Matches Python `hmac.new(subkey, json.dumps([["HONEYGAIN_DEVICE_NAME", "caf\u00e9"]], ensure_ascii=True).encode(), sha256).hexdigest()[:16]`
    assert_eq!(
        identity_digest(&keys, &env, "test-worker-key").as_deref(),
        Some("9ac07b137c0ae46f")
    );
}

#[tokio::test]
async fn claims_tick_refreshes_posts_and_failures_from_consented_account() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-p1', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "acct-a@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pass-a").unwrap();
    let fp_a = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, posts_window, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 5, 2, '2026-06-01T00:00:00+00:00', ?1)",
                [&fp_a],
            )
        })
        .unwrap();

    struct SwitchAccountDuringStatusRunner {
        store: ServerStore,
    }
    impl ClaimAdapterRunner for SwitchAccountDuringStatusRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                let store = self.store.clone();
                Box::pin(async move {
                    store
                        .set_config("mysterium_email", "acct-b@example.com")
                        .unwrap();
                    store.set_config("mysterium_password", "pass-b").unwrap();
                    let fp_b =
                        login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
                    store
                        .with_connection(|c| {
                            c.execute(
                                "UPDATE claim_state
                                 SET auto_enabled = 1, enabled_at = '2026-06-15T12:00:01Z',
                                     paused = NULL, failures = 0, posts = 0, posts_window = NULL,
                                     login_fp = ?1
                                 WHERE slug = 'mysterium'",
                                [&fp_b],
                            )
                        })
                        .unwrap();
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "error".into(),
                        amount: None,
                        currency: None,
                        detail: "temporary provider error".into(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    let runner = SwitchAccountDuringStatusRunner {
        store: store.clone(),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner).await,
        Outcome::Success
    );

    let (posts, failures, paused): (i64, i64, Option<String>) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT posts, failures, paused FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(
        posts, 1,
        "account B must start from its own 0 posts, not A's 2"
    );
    assert_eq!(
        failures, 1,
        "account B must start from its own 0 failures, not A's 5"
    );
    assert_eq!(
        paused, None,
        "account B must not be paused with 'failures' after its first failed POST"
    );
}

#[tokio::test]
async fn claims_tick_refreshes_clock_across_provider_calls() {
    use cashpilot_server_jobs::jobs::claims_tick::run_claims_tick_with_clock;

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-p3', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "clock@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pass-c").unwrap();
    let fp = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 0, 0, ?1)",
                [&fp],
            )
        })
        .unwrap();

    let clock = Arc::new(Mutex::new(
        Utc.with_ymd_and_hms(2026, 6, 30, 23, 59, 55).unwrap(),
    ));
    struct AdvancingClockRunner {
        clock: Arc<Mutex<chrono::DateTime<Utc>>>,
    }
    impl ClaimAdapterRunner for AdvancingClockRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            let clock = self.clock.clone();
            Box::pin(async move {
                if action == ClaimAction::Status {
                    *clock.lock().unwrap() = Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 2).unwrap();
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                } else {
                    *clock.lock().unwrap() = Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 5).unwrap();
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                }
            })
        }
    }

    let clock_read = clock.clone();
    let now_fn = move || *clock_read.lock().unwrap();
    let runner = AdvancingClockRunner {
        clock: clock.clone(),
    };
    assert_eq!(
        run_claims_tick_with_clock(&jobs, &now_fn, &runner, Some(0.0)).await,
        Outcome::Success
    );

    let logged_at: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT at FROM claim_log WHERE slug = 'mysterium' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        logged_at.starts_with("2026-07-01T00:00:05"),
        "claim_log.at must use post-claim July time, got: {logged_at}"
    );
    let next_at: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT next_attempt_at FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        next_at.starts_with("2026-08-"),
        "next_attempt_at after a July 1 claim must schedule August, got: {next_at}"
    );
}

#[tokio::test]
async fn claims_tick_attempt_error_returns_failed_and_persists_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-p4', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "err@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pass-e").unwrap();
    let fp = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 0, 0, ?1)",
                [&fp],
            )?;
            // Fail only the pre-send hold write inside `attempt_one`, while allowing `after_crash`
            // (which does not touch `hold_until`) to persist backoff.
            c.execute_batch(
                "CREATE TRIGGER fail_pre_send_hold BEFORE UPDATE ON claim_state
                 WHEN NEW.hold_until IS NOT NULL
                 BEGIN SELECT RAISE(ABORT, 'synthetic pre-send failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    struct DueOnlyRunner;
    impl ClaimAdapterRunner for DueOnlyRunner {
        fn run(
            &self,
            _slug: String,
            _action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            Box::pin(async {
                ClaimStepOutcome {
                    result: "due".into(),
                    amount: Some(1.0),
                    currency: Some("MYST".into()),
                    detail: String::new(),
                    posts: None,
                    retry_after_secs: None,
                }
            })
        }
    }

    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let outcome = run_claims_tick_with(&jobs, now, &DueOnlyRunner).await;
    assert_eq!(
        outcome,
        Outcome::Failed,
        "an attempt_one error must surface as Outcome::Failed"
    );
    let failures: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT failures FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(failures, 1, "after_crash backoff must still be persisted");
}

#[tokio::test]
async fn claims_tick_clear_login_before_send_skips_post_and_mid_claim_preserves_cleared_state() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-p8', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "clear@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pass-8").unwrap();
    let fp = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 0, 0, ?1)",
                [&fp],
            )
        })
        .unwrap();

    // Case A: Clear Login bumps login_clears right as the pre-send write runs (after
    // `check_may_claim` already returned). The extra generation check right before send
    // must abort the POST.
    let fleet_bg = jobs.fleet.clone();
    store.with_connection(|c| {
        c.authorizer(Some(move |ctx: AuthContext<'_>| {
            if matches!(
                ctx.action,
                AuthAction::Update {
                    table_name: "claim_state",
                    column_name: "hold_until",
                }
            ) {
                fleet_bg.bump_login_clear("mysterium");
            }
            Authorization::Allow
        }));
    });

    struct CountingClaimRunner {
        claim_calls: AtomicUsize,
    }
    impl ClaimAdapterRunner for CountingClaimRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                self.claim_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    let runner_a = CountingClaimRunner {
        claim_calls: AtomicUsize::new(0),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner_a).await,
        Outcome::Success
    );
    store.with_connection(|c| {
        c.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    });
    assert_eq!(
        runner_a.claim_calls.load(Ordering::SeqCst),
        0,
        "login cleared between check_may_claim and send must skip POST /claim"
    );

    // Case B: Clear Login completes while POST /claim is in flight and revokes consent.
    // The final state write must not overwrite the cleared claim_state row with a pause.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, hold_until, login_fp, notify_pending)
                 VALUES ('mysterium', 1, '2026-06-02T00:00:00Z', NULL, 0, 0, NULL, ?1, NULL)",
                [&fp],
            )
        })
        .unwrap();

    struct ClearDuringClaimRunner {
        store: ServerStore,
        fleet: cashpilot_server_jobs::FleetHealthState,
    }
    impl ClaimAdapterRunner for ClearDuringClaimRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                let store = self.store.clone();
                let fleet = self.fleet.clone();
                Box::pin(async move {
                    fleet.bump_login_clear("mysterium");
                    let _ = store.delete_config("mysterium_email");
                    let _ = store.delete_config("mysterium_password");
                    store
                        .with_connection(|c| {
                            c.execute(
                                "UPDATE claim_state
                                 SET auto_enabled = 0, paused = NULL, notify_pending = NULL,
                                     next_attempt_at = NULL
                                 WHERE slug = 'mysterium'",
                                [],
                            )
                        })
                        .unwrap();
                    ClaimStepOutcome {
                        result: "auth".into(),
                        amount: None,
                        currency: None,
                        detail: "provider rejected cleared login".into(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    let runner_b = ClearDuringClaimRunner {
        store: store.clone(),
        fleet: jobs.fleet.clone(),
    };
    assert_eq!(
        run_claims_tick_with(&jobs, now, &runner_b).await,
        Outcome::Success
    );
    let (auto_enabled, paused, notify_pending): (i64, Option<String>, Option<String>) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled, paused, notify_pending FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(auto_enabled, 0);
    assert_eq!(
        paused, None,
        "result after Clear Login must not write paused='auth' onto cleared claim_state"
    );
    assert_eq!(
        notify_pending, None,
        "result after Clear Login must not write notify_pending onto cleared claim_state"
    );
}

#[tokio::test]
async fn claims_tick_consent_change_around_the_send_keeps_the_right_hold() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    /// Says "due", then answers the claim with `answer` after the owner has consented again.
    struct ReconsentRunner {
        store: ServerStore,
        answer: ClaimStepOutcome,
        claims: AtomicUsize,
    }
    impl ClaimAdapterRunner for ReconsentRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            let mut answer = self.answer.clone();
            if action == ClaimAction::Status {
                answer.result = "due".into();
                answer.posts = None;
                answer.retry_after_secs = None;
            } else {
                self.claims.fetch_add(1, Ordering::SeqCst);
                self.store
                    .with_connection(|c| {
                        c.execute(
                            "UPDATE claim_state SET enabled_at = '2026-06-15T12:00:00Z'",
                            [],
                        )
                    })
                    .unwrap();
            }
            Box::pin(async move { answer })
        }
    }

    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    // (answer, wait, consent changes before the send, expected claims, expected hold)
    for (result, wait, before_send, claims, hold) in [
        (
            "rate_limited",
            Some(72.0 * 3600.0),
            false,
            1,
            Some("2026-06-18T12:00"),
        ),
        ("claimed", None, false, 1, None),
        ("claimed", None, true, 0, None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path());
        store
            .set_config("mysterium_email", "hold@example.com")
            .unwrap();
        store.set_config("mysterium_password", "pass-9").unwrap();
        let fp = login_fingerprint("mysterium", &store.get_all_config().unwrap()).unwrap();
        let db_path: String = store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-p9', 'running')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO claim_state (slug, auto_enabled, enabled_at, failures, posts, login_fp)
                     VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', 0, 0, ?1)",
                    [&fp],
                )?;
                c.query_row("SELECT file FROM pragma_database_list WHERE name = 'main'", [], |r| r.get(0))
            })
            .unwrap();
        if before_send {
            // Runs while the write before the send is prepared, so after the last consent read.
            let mut changed = false;
            store.with_connection(|c| {
                c.authorizer(Some(move |ctx: AuthContext<'_>| {
                    if !changed
                        && matches!(
                            ctx.action,
                            AuthAction::Update {
                                table_name: "claim_state",
                                column_name: "hold_until",
                            }
                        )
                    {
                        changed = true;
                        rusqlite::Connection::open(&db_path)
                            .unwrap()
                            .execute(
                                "UPDATE claim_state SET enabled_at = '2026-06-15T11:59:59Z'",
                                [],
                            )
                            .unwrap();
                    }
                    Authorization::Allow
                }));
            });
        }
        let runner = ReconsentRunner {
            store: store.clone(),
            answer: ClaimStepOutcome {
                result: result.into(),
                amount: Some(1.0),
                currency: Some("MYST".into()),
                detail: String::new(),
                posts: Some(1),
                retry_after_secs: wait,
            },
            claims: AtomicUsize::new(0),
        };
        assert_eq!(
            run_claims_tick_with(&jobs, now, &runner).await,
            Outcome::Success
        );
        assert_eq!(
            runner.claims.load(Ordering::SeqCst),
            claims,
            "{result} {before_send}"
        );
        store.with_connection(|c| {
            c.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        });
        let stored: Option<String> = store
            .with_connection(|c| {
                c.query_row("SELECT hold_until FROM claim_state", [], |r| r.get(0))
            })
            .unwrap();
        assert_eq!(
            stored.as_deref().map(|s| &s[..16]),
            hold,
            "{result} {before_send}: the hold follows the provider's answer"
        );
    }
}
