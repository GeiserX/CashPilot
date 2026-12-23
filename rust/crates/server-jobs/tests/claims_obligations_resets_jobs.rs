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
            run_claims_tick_with,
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

    let pushed: Arc<Mutex<BTreeMap<i64, f64>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let pushed_c = pushed.clone();
    let _ = jobs.session_epoch_sink.set(Arc::new(move |uid, ts| {
        pushed_c.lock().unwrap().insert(uid, ts);
    }));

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
    assert_eq!(
        *pushed.lock().unwrap(),
        map,
        "sink must receive every merged epoch"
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

    // 2. Only (2, "proxybase", 1) was started; already-running honeygain was cleared without start;
    //    removing copy repocket was NEVER started; p2 earnapp failed 503 and stayed stopped_by_cap=1.
    assert_eq!(
        *caller.started.lock().unwrap(),
        vec![(2, "proxybase".to_owned(), 1)]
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
        vec![(2, "proxybase".to_owned(), 1), (2, "earnapp".to_owned(), 2)]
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

    // Configure Mysterium credentials and compute login fingerprint.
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
                        result: "unknown".into(),
                        amount: None,
                        currency: None,
                        detail: "timeout".into(),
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

    // Verify unknown outcome stays "unknown" in claim_log (never fabricated as claimed/not_due).
    let logged_result: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT result FROM claim_log WHERE slug = 'mysterium' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(logged_result, "unknown");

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
    let aborted = tokio::time::timeout(
        Duration::from_millis(80),
        run_claims_tick_with(&jobs, now, &crash_runner),
    )
    .await;
    assert!(aborted.is_err(), "simulated crash must abort mid-POST");
    assert_eq!(crash_runner.claim_calls.load(Ordering::SeqCst), 1);
    // Next tick after restart MUST NOT send a second claim because pre-send hold_until persisted!
    let retry_res = tokio::time::timeout(
        Duration::from_secs(2),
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
        Outcome::Success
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
