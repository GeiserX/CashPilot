//! Post-collection maintenance (`DesktopPostCycle`) and concurrent two-instance
//! tests.

use cashpilot_desktop_app::{AppEvent, BoxFuture};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{
    AnnounceDeploymentsFn, Collected, ContainerLister, DesktopPostCycle, EarningsApp, FleetSweeper,
    PostCycle, ProviderError, ServiceMeta,
};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;

fn svc(slug: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: slug.into(),
        status: "active".into(),
        ..Default::default()
    }
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn ok(platform: &str, balance: f64, currency: &str) -> Result<Collected, ProviderError> {
    Ok(Collected {
        platform: platform.into(),
        balance,
        currency: currency.into(),
        pool_address_hash: String::new(),
        withdrawable_only: false,
    })
}

fn app_errors(h: &Harness, wanted_scope: &str) -> Vec<String> {
    h.sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            AppEvent::Error { scope, error } if scope == wanted_scope => Some(error),
            _ => None,
        })
        .collect()
}

fn all_app_errors(h: &Harness) -> Vec<(String, String)> {
    h.sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            AppEvent::Error { scope, error } => Some((scope, error)),
            _ => None,
        })
        .collect()
}

/// The purge is off in the app, and these tests are about it.
fn with_purge(
    earnings: &Arc<EarningsApp>,
    containers: Option<Arc<dyn ContainerLister>>,
    fleet: Option<Arc<dyn FleetSweeper>>,
    announce: Option<AnnounceDeploymentsFn>,
) -> DesktopPostCycle {
    DesktopPostCycle::new(earnings, containers, fleet, announce).with_purge()
}

struct StubContainers {
    result: Mutex<Result<BTreeSet<String>, String>>,
    order: Option<Arc<Mutex<Vec<&'static str>>>>,
}

impl ContainerLister for StubContainers {
    fn list_running_copy1_slugs<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<BTreeSet<String>, String>> {
        if let Some(order) = &self.order {
            order.lock().unwrap().push("health");
        }
        let res = self.result.lock().unwrap().clone();
        Box::pin(async move { res })
    }
}

struct StubFleet {
    result: Mutex<Result<(u64, u64), String>>,
    order: Option<Arc<Mutex<Vec<&'static str>>>>,
    thresholds: Mutex<Vec<(i64, i64, i64)>>,
}

impl FleetSweeper for StubFleet {
    fn sweep_stale_fleet_devices(
        &self,
        offline_after_secs: i64,
        mobile_offline_after_secs: i64,
        reap_after_secs: i64,
    ) -> Result<(u64, u64), String> {
        self.thresholds.lock().unwrap().push((
            offline_after_secs,
            mobile_offline_after_secs,
            reap_after_secs,
        ));
        if let Some(order) = &self.order {
            order.lock().unwrap().push("sweep");
        }
        self.result.lock().unwrap().clone()
    }
}

/// Real SQLite fleet sweeper using `DesktopApp::with_store_mut` + `Store::write`
/// so two-instance concurrency exercises real SQLite write contention.
struct StoreBackedSweeper {
    desktop: Arc<cashpilot_desktop_app::DesktopApp>,
}

impl FleetSweeper for StoreBackedSweeper {
    fn sweep_stale_fleet_devices(
        &self,
        offline_after_secs: i64,
        mobile_offline_after_secs: i64,
        reap_after_secs: i64,
    ) -> Result<(u64, u64), String> {
        let now = chrono::Utc::now();
        let offline_cutoff = (now - chrono::Duration::seconds(offline_after_secs))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mobile_cutoff = (now - chrono::Duration::seconds(mobile_offline_after_secs))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let reap_cutoff = (now - chrono::Duration::seconds(reap_after_secs))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.desktop
            .with_store_mut(|s| {
                s.write(|tx| {
                    let offlined = tx.execute(
                        "UPDATE fleet_devices SET status = 'offline', updated_at = datetime('now') \
                         WHERE status != 'offline' \
                           AND ((kind = 'mobile' AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?1)) \
                             OR (kind != 'mobile' AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?2)))",
                        params![mobile_cutoff, offline_cutoff],
                    )? as u64;
                    let reaped = tx.execute(
                        "DELETE FROM fleet_devices \
                         WHERE status = 'offline' \
                           AND api_key_hash = '' AND key_confirmed = 0 \
                           AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?1)",
                        params![reap_cutoff],
                    )? as u64;
                    Ok((offlined, reaped))
                })
            })?
            .map_err(|e| e.to_string())
    }
}

/// Exact step order (`sample_health` -> `purge_old_data` -> `sweep_fleet`)
/// and failure isolation (health list error does not skip purge or sweep;
/// sweep error emits `fleet` error without announcing).
#[tokio::test]
async fn post_cycle_runs_health_then_purge_then_sweep_and_isolates_failures() {
    let dir = TempDir::new().unwrap();
    let h = started(
        dir.path(),
        vec![svc("honeygain"), svc("earnapp")],
        NOW_MS,
        &[],
        &[],
    );

    // Seed two deployments and one expired platform with two old rows.
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                for slug in ["honeygain", "earnapp"] {
                    tx.execute(
                        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                         VALUES(?1, 'cid', ?1, 'img:1', 'running', 'docker', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                        params![slug],
                    )?;
                }
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-old', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-old', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let order = Arc::new(Mutex::new(Vec::new()));
    let order_purge = Arc::clone(&order);
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                order_purge.lock().unwrap().push("purge");
                Ok(())
            })));
        })
        .unwrap();

    let mut running = BTreeSet::new();
    running.insert("honeygain".to_owned());

    let fleet = Arc::new(StubFleet {
        result: Mutex::new(Ok((0, 0))),
        order: Some(Arc::clone(&order)),
        thresholds: Mutex::new(Vec::new()),
    });
    let post = with_purge(
        &h.earnings,
        Some(Arc::new(StubContainers {
            result: Mutex::new(Ok(running)),
            order: Some(Arc::clone(&order)),
        })),
        Some(Arc::clone(&fleet) as Arc<_>),
        None,
    );

    post.after_collect(CancellationToken::new()).await;

    assert_eq!(*order.lock().unwrap(), vec!["health", "purge", "sweep"]);
    assert_eq!(
        *fleet.thresholds.lock().unwrap(),
        vec![(180, 45 * 60, 60 * 60)],
        "sweep_fleet must pass the canonical offline, mobile-offline, and reap thresholds"
    );

    let events: Vec<(String, String)> = h
        .desktop
        .with_store(|s| {
            let mut stmt = s
                .connection()
                .prepare("SELECT slug, event FROM runtime_events ORDER BY slug")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        })
        .unwrap();
    assert_eq!(
        events,
        vec![
            ("earnapp".to_owned(), "health_down".to_owned()),
            ("honeygain".to_owned(), "health_up".to_owned()),
        ]
    );

    // Expired platform was pruned from 2 rows to 1.
    let expired_count: i64 = h
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM earnings WHERE platform = 'expired'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(expired_count, 1);

    // Now test failure isolation: health list fails AND sweep fails; purge still runs.
    let announcements = Arc::new(AtomicUsize::new(0));
    let ann = Arc::clone(&announcements);
    let post_fail = with_purge(
        &h.earnings,
        Some(Arc::new(StubContainers {
            result: Mutex::new(Err("runtime unavailable".to_owned())),
            order: None,
        })),
        Some(Arc::new(StubFleet {
            result: Mutex::new(Err("fleet db err".to_owned())),
            order: None,
            thresholds: Mutex::new(Vec::new()),
        })),
        Some(Arc::new(move || {
            ann.fetch_add(1, Ordering::SeqCst);
        })),
    );
    post_fail.after_collect(CancellationToken::new()).await;

    assert_eq!(app_errors(&h, "health"), vec!["runtime unavailable"]);
    assert_eq!(app_errors(&h, "fleet"), vec!["fleet db err"]);
    assert_eq!(announcements.load(Ordering::SeqCst), 0);
}

/// As long as a writer goes past `Store::write`, a collection deletes nothing, however old it is.
#[tokio::test]
async fn a_collection_deletes_no_old_data() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![svc("honeygain")], NOW_MS, &[], &[]);
    let old = |s: &mut cashpilot_store_desktop::Store| {
        s.write(|tx| {
            for day in ["2020-01-01", "2020-02-01"] {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('honeygain', 'a', 1.0, 'USD', ?1)",
                    [format!("{day}T00:00:00Z")],
                )?;
            }
            Ok(())
        })
    };
    h.desktop.with_store_mut(old).unwrap().unwrap();
    let left = || {
        let count = "SELECT COUNT(*) FROM earnings";
        let count = |s: &cashpilot_store_desktop::Store| {
            s.connection().query_row(count, [], |r| r.get::<_, i64>(0))
        };
        h.desktop.with_store(count).unwrap().unwrap()
    };
    let post = DesktopPostCycle::new(&h.earnings, None, None, None);
    h.earnings.set_post_cycle(Arc::new(post));
    h.earnings.collect_all(CancellationToken::new()).await;
    assert_eq!(left(), 2);

    // With the purge on, the same collection does delete one of them.
    let post = with_purge(&h.earnings, None, None, None);
    h.earnings.set_post_cycle(Arc::new(post));
    h.earnings.collect_all(CancellationToken::new()).await;
    assert_eq!(left(), 1);
}

/// `sample_health` does not call the container lister when there are no deployments.
#[tokio::test]
async fn sample_health_skips_lister_when_no_deployments() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    let post = with_purge(
        &h.earnings,
        Some(Arc::new(StubContainers {
            result: Mutex::new(Err("should not be called".to_owned())),
            order: None,
        })),
        None,
        None,
    );
    post.after_collect(CancellationToken::new()).await;
    assert!(app_errors(&h, "health").is_empty());
}

/// `announce_deployments` (`deployment:changed`) is called only when
/// `offlined > 0 || reaped > 0`.
#[tokio::test]
async fn post_cycle_emits_deployment_changed_only_when_sweep_changes_state() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    let announcements = Arc::new(AtomicUsize::new(0));
    let fleet = Arc::new(StubFleet {
        result: Mutex::new(Ok((0, 0))),
        order: None,
        thresholds: Mutex::new(Vec::new()),
    });
    let ann = Arc::clone(&announcements);
    let post = with_purge(
        &h.earnings,
        None,
        Some(Arc::clone(&fleet) as Arc<_>),
        Some(Arc::new(move || {
            ann.fetch_add(1, Ordering::SeqCst);
        })),
    );

    // (0, 0) -> no announcement.
    post.after_collect(CancellationToken::new()).await;
    assert_eq!(announcements.load(Ordering::SeqCst), 0);

    // (1, 0) -> announces.
    *fleet.result.lock().unwrap() = Ok((1, 0));
    post.after_collect(CancellationToken::new()).await;
    assert_eq!(announcements.load(Ordering::SeqCst), 1);

    // (0, 2) -> announces.
    *fleet.result.lock().unwrap() = Ok((0, 2));
    post.after_collect(CancellationToken::new()).await;
    assert_eq!(announcements.load(Ordering::SeqCst), 2);
}

/// `PurgeError::Refused` surfaces as `app:error("store", ...)`, while
/// `PurgeError::Deferred` logs only and emits no `app:error`.
#[tokio::test]
async fn post_cycle_surfaces_refused_as_app_error_and_only_logs_deferred() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);

    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);

    // Deferred: short budget expires -> 0 `app:error("store", ...)`.
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_budget(Some(Duration::from_millis(30)));
            s.set_purge_after_delete_hook(Some(Box::new(|_conn, _ids, _deadline| {
                std::thread::sleep(Duration::from_millis(70));
                Ok(())
            })));
        })
        .unwrap();
    post.after_collect(CancellationToken::new()).await;
    assert!(
        app_errors(&h, "store").is_empty(),
        "deferred purge must not emit app:error"
    );

    // Refused: deleted-ID mismatch -> emits `app:error("store", ...)`.
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_budget(None);
            s.set_purge_after_delete_hook(Some(Box::new(|_conn, ids, _deadline| {
                ids.push(777_777);
                Ok(())
            })));
        })
        .unwrap();
    post.after_collect(CancellationToken::new()).await;
    let store_errs = app_errors(&h, "store");
    assert_eq!(store_errs.len(), 1);
    assert!(store_errs[0].contains("retention refused"));
}

/// Two `DesktopApp` + `EarningsApp` + `DesktopPostCycle` instances on one
/// `TempDir` run `collect_all` concurrently with 0 `SQLITE_BUSY`, 1
/// `earnings_accounts` row per account, identical `daily_balances` /
/// `EarningsSummary` deltas vs single-instance run, exact expired purge once,
/// and idempotent sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_same_folder_collect_and_maintain_without_corruption() {
    let services = vec![svc("honeygain"), svc("earnapp")];
    let hg_creds = map(&[("HONEYGAIN_EMAIL", "member-hg-alpha")]);
    let ea_creds = map(&[("EARNAPP_OAUTH_TOKEN", "opaque-ea-alpha")]);

    // --- Baseline: single-instance run ---
    let single_dir = TempDir::new().unwrap();
    let single = started(single_dir.path(), services.clone(), NOW_MS, &[], &[]);
    single
        .earnings
        .save_credentials("honeygain", &hg_creds)
        .unwrap();
    single
        .earnings
        .save_credentials("earnapp", &ea_creds)
        .unwrap();
    single
        .collectors
        .answer("honeygain", ok("honeygain", 12.5, "USD"));
    single
        .collectors
        .answer("earnapp", ok("earnapp", 7.25, "USD"));
    let single_post = Arc::new(with_purge(
        &single.earnings,
        None,
        Some(Arc::new(StoreBackedSweeper {
            desktop: Arc::clone(&single.desktop),
        })),
        None,
    ));
    single.earnings.set_post_cycle(single_post);
    single.earnings.collect_all(CancellationToken::new()).await;
    let single_summary = single.earnings.get_earnings_summary().unwrap();

    // --- Concurrent: two instances sharing one TempDir and one keychain ---
    let shared_keychain = Arc::new(cashpilot_desktop_app::FakeKeychain::default());
    let make_instance = |dir: &std::path::Path| {
        let sink = Arc::new(cashpilot_desktop_app::RecordingEventSink::new());
        let mut engines = cashpilot_desktop_earnings::testing::fake_engines();
        engines.keychain = Arc::clone(&shared_keychain) as Arc<_>;
        let desktop = Arc::new(cashpilot_desktop_app::DesktopApp::new(
            engines,
            Arc::clone(&sink) as Arc<_>,
        ));
        let mut opts = cashpilot_desktop_app::StartupOptions::new(dir);
        opts.os_locales = vec!["en-US".to_owned()];
        opts.hostname = "test-host".to_owned();
        desktop.startup(opts).expect("startup succeeds");

        let clock = Arc::new(cashpilot_desktop_earnings::ManualClock::new(NOW_MS));
        let exchange = Arc::new(cashpilot_desktop_earnings::Exchange::new(
            Arc::new(cashpilot_desktop_earnings::testing::NoRates),
            Arc::clone(&clock) as Arc<_>,
        ));
        let mut fiat = BTreeMap::new();
        fiat.insert("USD".to_owned(), 1.0);
        exchange.set_rates(fiat, BTreeMap::new(), Some(NOW_MS.div_euclid(1000)));
        let catalog = Arc::new(cashpilot_desktop_earnings::FakeEarningsCatalog::new(vec![
            svc("honeygain"),
            svc("earnapp"),
        ]));
        let collectors = Arc::new(cashpilot_desktop_earnings::FakeCollectorRegistry::default());
        let events = Arc::new(cashpilot_desktop_earnings::RecordingEarningsEvents::default());
        let earnings = cashpilot_desktop_earnings::EarningsApp::new(
            Arc::clone(&desktop),
            cashpilot_desktop_earnings::EarningsDeps {
                catalog: Arc::clone(&catalog) as Arc<_>,
                exchange,
                collectors: Arc::clone(&collectors) as Arc<_>,
                checker: None,
                clock: Arc::clone(&clock) as Arc<_>,
            },
        );
        earnings.set_events(Arc::clone(&events) as Arc<_>);
        Harness {
            earnings,
            desktop,
            sink,
            collectors,
            events,
            catalog,
            clock,
        }
    };

    let shared_dir = TempDir::new().unwrap();
    let h1 = make_instance(shared_dir.path());
    let h2 = make_instance(shared_dir.path());

    h1.earnings
        .save_credentials("honeygain", &hg_creds)
        .unwrap();
    h1.earnings.save_credentials("earnapp", &ea_creds).unwrap();

    // Seed expired earnings + stale fleet devices on the shared DB.
    h1.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-old', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-old', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO fleet_devices(name, kind, status, last_seen, created_at, updated_at) \
                     VALUES('stale-w', 'worker', 'online', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO fleet_devices(name, kind, status, last_seen, created_at, updated_at) \
                     VALUES('dead-w', 'worker', 'offline', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    for h in [&h1, &h2] {
        h.collectors
            .answer("honeygain", ok("honeygain", 12.5, "USD"));
        h.collectors.answer("earnapp", ok("earnapp", 7.25, "USD"));
        let post = Arc::new(with_purge(
            &h.earnings,
            None,
            Some(Arc::new(StoreBackedSweeper {
                desktop: Arc::clone(&h.desktop),
            })),
            None,
        ));
        h.earnings.set_post_cycle(post);
    }

    let e1 = Arc::clone(&h1.earnings);
    let e2 = Arc::clone(&h2.earnings);
    let (r1, r2) = tokio::join!(
        tokio::spawn(async move { e1.collect_all(CancellationToken::new()).await }),
        tokio::spawn(async move { e2.collect_all(CancellationToken::new()).await }),
    );
    r1.unwrap();
    r2.unwrap();

    // 0 SQLITE_BUSY or other app errors across both instances.
    assert!(
        all_app_errors(&h1).is_empty(),
        "h1 errors: {:?}",
        all_app_errors(&h1)
    );
    assert!(
        all_app_errors(&h2).is_empty(),
        "h2 errors: {:?}",
        all_app_errors(&h2)
    );

    // Exactly 1 earnings_accounts row per account (honeygain + earnapp = 2).
    let acct_count: i64 = h1
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row("SELECT COUNT(*) FROM earnings_accounts", [], |r| r.get(0))
                .unwrap()
        })
        .unwrap();
    assert_eq!(acct_count, 2);

    // Expired platform pruned to its 1 latest row.
    let expired_count: i64 = h1
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM earnings WHERE platform = 'expired'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(expired_count, 1);

    // Fleet sweep was idempotent: stale-w was offlined and reaped (last_seen 2020),
    // dead-w was reaped -> 0 rows left, and a follow-up sweep returns (0, 0).
    let fleet_count: i64 = h1
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row("SELECT COUNT(*) FROM fleet_devices", [], |r| r.get(0))
                .unwrap()
        })
        .unwrap();
    assert_eq!(fleet_count, 0);

    // EarningsSummary matches the single-instance run (excluding the seeded
    // expired platform which only exists in the shared DB).
    let shared_summary = h1.earnings.get_earnings_summary().unwrap();
    assert_eq!(shared_summary.daily, single_summary.daily);
    assert!(
        (shared_summary.today - single_summary.today).abs() < 1e-9,
        "today mismatch: shared={} single={}",
        shared_summary.today,
        single_summary.today
    );
    assert!(
        (shared_summary.month - single_summary.month).abs() < 1e-9,
        "month mismatch: shared={} single={}",
        shared_summary.month,
        single_summary.month
    );
}

#[tokio::test(flavor = "current_thread")]
async fn purge_does_not_block_with_store_reads_or_current_thread_runtime() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            })));
        })
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    let desktop = Arc::clone(&h.desktop);
    let observer = async move {
        entered_rx.await.expect("purge reached hook");
        let timer_start = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let timer_elapsed = timer_start.elapsed();
        let read_start = std::time::Instant::now();
        let count: i64 = desktop
            .with_store(|s| {
                s.connection()
                    .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
                    .unwrap()
            })
            .unwrap();
        let read_elapsed = read_start.elapsed();
        let _ = release_tx.send(());
        (count, timer_elapsed, read_elapsed)
    };

    let (_, (count, timer_elapsed, read_elapsed)) =
        tokio::join!(post.after_collect(CancellationToken::new()), observer);

    assert_eq!(count, 2, "reader sees pre-commit rows while purge is held");
    assert!(
        timer_elapsed < Duration::from_secs(2),
        "current-thread timer must not stall behind purge, took {timer_elapsed:?}"
    );
    assert!(
        read_elapsed < Duration::from_secs(2),
        "with_store read must not wait for purge, took {read_elapsed:?}"
    );
}

#[tokio::test]
async fn post_cycle_uses_configured_retention_days() {
    let dir = TempDir::new().unwrap();
    // Settings without an identity are the folder of an earlier version, which is copied first.
    cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None).unwrap();
    std::fs::write(dir.path().join("config.json"), r#"{"retentionDays": 3650}"#).unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    assert_eq!(h.earnings.retention_days(), 3650);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('silent', 'acct-1', 1.0, 'USD', strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-500 days'))",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('silent', 'acct-1', 2.0, 'USD', strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-499 days'))",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    post.after_collect(CancellationToken::new()).await;

    let count: i64 = h
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM earnings WHERE platform = 'silent'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(
        count, 2,
        "500-day-old silent platform rows must be kept under 3650-day configured retention"
    );
}

#[tokio::test]
async fn sample_health_continues_when_one_event_write_fails() {
    let dir = TempDir::new().unwrap();
    let h = started(
        dir.path(),
        vec![svc("aaa-bad"), svc("zzz-good")],
        NOW_MS,
        &[],
        &[],
    );
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                for slug in ["aaa-bad", "zzz-good"] {
                    tx.execute(
                        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                         VALUES(?1, 'cid', ?1, 'img:1', 'running', 'docker', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                        params![slug],
                    )?;
                }
                tx.execute_batch(
                    "CREATE TRIGGER reject_bad_health BEFORE INSERT ON runtime_events \
                     WHEN NEW.slug = 'aaa-bad' \
                     BEGIN SELECT RAISE(ABORT, 'injected event write error'); END;",
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let mut running = BTreeSet::new();
    running.insert("aaa-bad".to_owned());
    running.insert("zzz-good".to_owned());

    let post = with_purge(
        &h.earnings,
        Some(Arc::new(StubContainers {
            result: Mutex::new(Ok(running)),
            order: None,
        })),
        None,
        None,
    );
    post.sample_health(CancellationToken::new()).await;

    let recorded: Vec<(String, String)> = h
        .desktop
        .with_store(|s| {
            let mut stmt = s
                .connection()
                .prepare("SELECT slug, event FROM runtime_events ORDER BY slug")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        })
        .unwrap();
    assert_eq!(
        recorded,
        vec![("zzz-good".to_owned(), "health_up".to_owned())],
        "failure recording one deployment must not stop subsequent health samples"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_insert_through_with_store_mut_succeeds_after_held_purge() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            })));
        })
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    let purge_task = tokio::spawn(async move { post.purge_old_data().await });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let desktop = Arc::clone(&h.desktop);
    let writer = std::thread::spawn(move || {
        desktop
            .with_store_mut(|s| {
                s.connection().execute(
                    "INSERT INTO runtime_events(slug, event, detail, created_at) \
                     VALUES('direct', 'ok', '', datetime('now'))",
                    [],
                )
            })
            .unwrap()
    });

    // Hold longer than SQLite's 250ms busy_timeout so an ungated direct INSERT fails.
    std::thread::sleep(Duration::from_millis(450));
    let _ = release_tx.send(());

    let insert_res = writer.join().unwrap();
    purge_task.await.unwrap();
    assert!(
        insert_res.is_ok(),
        "direct INSERT through with_store_mut must wait for purge and succeed, got {insert_res:?}"
    );
    let ev_count: i64 = h
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM runtime_events WHERE slug = 'direct'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(ev_count, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_store_read_returns_immediately_while_writer_waits_for_held_purge() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            })));
        })
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    let purge_task = tokio::spawn(async move { post.purge_old_data().await });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let writer_desktop = Arc::clone(&h.desktop);
    let (writer_started_tx, writer_started_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let _ = writer_started_tx.send(());
        writer_desktop
            .with_store_mut(|s| {
                s.write(|tx| {
                    tx.execute(
                        "INSERT INTO runtime_events(slug, event, detail, created_at) \
                         VALUES('queued', 'ok', '', datetime('now'))",
                        [],
                    )?;
                    Ok(())
                })
            })
            .unwrap()
            .unwrap();
    });
    writer_started_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    // Give the writer time to block on the purge gate.
    std::thread::sleep(Duration::from_millis(120));

    // Read on another thread while purge is held and writer is waiting.
    let reader_desktop = Arc::clone(&h.desktop);
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let count: i64 = reader_desktop
            .with_store(|s| {
                s.connection()
                    .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
                    .unwrap()
            })
            .unwrap();
        let _ = read_tx.send(count);
    });

    // Release purge ONLY AFTER the read comes back (fail fast at 2s if blocked).
    let read_res = read_rx.recv_timeout(Duration::from_secs(2));
    let _ = release_tx.send(());

    reader.join().unwrap();
    writer.join().unwrap();
    purge_task.await.unwrap();

    let count = read_res.expect("with_store read must not block behind a waiting writer");
    assert_eq!(
        count, 2,
        "read must see pre-commit snapshot while purge is held"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn purge_waits_for_with_store_mut_permit_and_defers_when_budget_expires() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], NOW_MS, &[], &[]);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })?;
            s.set_purge_budget(Some(Duration::from_millis(80)));
            Ok::<_, cashpilot_store_desktop::Error>(())
        })
        .unwrap()
        .unwrap();

    let handle = h.desktop.with_store(|s| s.purge_handle()).unwrap();
    let (in_closure_tx, in_closure_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let writer_desktop = Arc::clone(&h.desktop);
    let writer = std::thread::spawn(move || {
        writer_desktop
            .with_store_mut(|_s| {
                let _ = in_closure_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            })
            .unwrap();
    });

    in_closure_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer entered with_store_mut");

    let purge_res = handle.purge_old_data(400);
    let _ = release_tx.send(());
    writer.join().unwrap();

    assert!(
        matches!(
            purge_res,
            Err(cashpilot_store_desktop::PurgeError::Deferred(_))
        ),
        "purge must wait for active with_store_mut permit and defer on budget expiry, got {purge_res:?}"
    );
    let count: i64 = h
        .desktop
        .with_store(|s| {
            s.connection()
                .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
                .unwrap()
        })
        .unwrap();
    assert_eq!(count, 2, "deferred purge must delete nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_store_read_returns_immediately_while_save_credentials_waits_for_held_purge() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![svc("honeygain")], NOW_MS, &[], &[]);
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            })));
        })
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    let purge_task = tokio::spawn(async move { post.purge_old_data().await });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let writer_desktop = Arc::clone(&h.desktop);
    let (writer_started_tx, writer_started_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let _ = writer_started_tx.send(());
        writer_desktop
            .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "member-hg-alpha")]))
            .unwrap();
    });
    writer_started_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    std::thread::sleep(Duration::from_millis(120));

    let reader_desktop = Arc::clone(&h.desktop);
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let count: i64 = reader_desktop
            .with_store(|s| {
                s.connection()
                    .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
                    .unwrap()
            })
            .unwrap();
        let _ = read_tx.send(count);
    });

    let read_res = read_rx.recv_timeout(Duration::from_secs(2));
    let _ = release_tx.send(());

    reader.join().unwrap();
    writer.join().unwrap();
    purge_task.await.unwrap();

    let count = read_res.expect("with_store read must not block behind save_credentials");
    assert_eq!(count, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_store_read_returns_immediately_while_delete_credentials_waits_for_held_purge() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![svc("honeygain")], NOW_MS, &[], &[]);
    h.desktop
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "member-hg-alpha")]))
        .unwrap();
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                     VALUES('expired', 'acct-1', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                    [],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    h.desktop
        .with_store_mut(|s| {
            s.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            })));
        })
        .unwrap();

    let post = with_purge(&h.earnings, None, None, None);
    let purge_task = tokio::spawn(async move { post.purge_old_data().await });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let writer_desktop = Arc::clone(&h.desktop);
    let (writer_started_tx, writer_started_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let _ = writer_started_tx.send(());
        writer_desktop.delete_credentials("honeygain").unwrap();
    });
    writer_started_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    std::thread::sleep(Duration::from_millis(120));

    let reader_desktop = Arc::clone(&h.desktop);
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let count: i64 = reader_desktop
            .with_store(|s| {
                s.connection()
                    .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
                    .unwrap()
            })
            .unwrap();
        let _ = read_tx.send(count);
    });

    let read_res = read_rx.recv_timeout(Duration::from_secs(2));
    let _ = release_tx.send(());

    reader.join().unwrap();
    writer.join().unwrap();
    purge_task.await.unwrap();

    let count = read_res.expect("with_store read must not block behind delete_credentials");
    assert_eq!(count, 2);
}

/// The app owns the hook and the hook points back at the app. Once nobody else holds them,
/// both go, and with them the open store.
#[tokio::test]
async fn an_installed_post_cycle_does_not_keep_the_apps_alive() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![svc("honeygain")], NOW_MS, &[], &[]);
    let sweeper = StoreBackedSweeper {
        desktop: Arc::clone(&h.desktop),
    };
    h.earnings.set_post_cycle(Arc::new(with_purge(
        &h.earnings,
        None,
        Some(Arc::new(sweeper)),
        None,
    )));
    h.earnings.collect_all(CancellationToken::new()).await;
    let earnings = Arc::downgrade(&h.earnings);
    let desktop = Arc::downgrade(&h.desktop);
    drop(h);
    assert!(
        earnings.upgrade().is_none(),
        "the earnings app is still there"
    );
    assert!(
        desktop.upgrade().is_none(),
        "the desktop app is still there"
    );
}

/// A hook that outlives its app ends without a listing, a sweep or an error.
#[tokio::test]
async fn a_post_cycle_without_its_app_does_nothing() {
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![svc("honeygain")], NOW_MS, &[], &[]);
    let order = Arc::new(Mutex::new(Vec::new()));
    let hook = with_purge(
        &h.earnings,
        Some(Arc::new(StubContainers {
            result: Mutex::new(Err("no listing".into())),
            order: Some(Arc::clone(&order)),
        })),
        Some(Arc::new(StubFleet {
            result: Mutex::new(Err("no sweep".into())),
            order: Some(Arc::clone(&order)),
            thresholds: Mutex::default(),
        })),
        None,
    );
    let sink = Arc::clone(&h.sink);
    drop(h);
    let before = sink.events().len();
    hook.after_collect(CancellationToken::new()).await;
    assert!(order.lock().unwrap().is_empty());
    assert_eq!(sink.events().len(), before);
}
