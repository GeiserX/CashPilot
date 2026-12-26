//! E03, E09 and E10 vectors from Go `app.go` collection paths and
//! `internal/collectors/collectors_test.go` at `9aeb83bc`: the DB rows and
//! the `earnings:changed` events each job writes.

use cashpilot_desktop_app::{AppEvent, ERR_SETTINGS_LOCKED};
use cashpilot_desktop_earnings::collect::{
    ERR_BALANCE_ACCOUNT_CHANGED, ERR_JOINED_NO_COLLECT, EVENT_EARNINGS_CHANGED, account_selector,
    redact_url_secrets, scrub_credentials,
};
use cashpilot_desktop_earnings::store::StoredEarnings;
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{Collected, ProviderError, ServiceMeta};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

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

fn app(dir: &TempDir) -> Harness {
    started(
        dir.path(),
        vec![svc("honeygain"), svc("mysterium"), svc("earnapp")],
        NOW_MS,
        &[("MYST", 0.25)],
        &[],
    )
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
        ..Collected::default()
    })
}

fn rows(h: &Harness) -> Vec<StoredEarnings> {
    h.desktop
        .with_store(|s| {
            let mut stmt = s
                .connection()
                .prepare(
                    "SELECT account_id, platform, balance, currency, error, error_kind, \
                     pool_address_hash, fx_rate_usd, created_at FROM earnings ORDER BY id",
                )
                .unwrap();
            stmt.query_map([], |r| {
                Ok(StoredEarnings {
                    account_id: r.get(0)?,
                    platform: r.get(1)?,
                    balance: r.get(2)?,
                    currency: r.get(3)?,
                    error: r.get(4)?,
                    error_kind: r.get(5)?,
                    pool_address_hash: r.get(6)?,
                    fx_rate_usd: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        })
        .unwrap()
}

fn collector_errors(h: &Harness) -> Vec<String> {
    h.sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            AppEvent::Error { scope, error } if scope == "collector" => Some(error),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn collect_service_saves_one_row_under_the_account_and_says_so() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 7.25, "USD"));
    let record = h.earnings.collect_service("honeygain").await.unwrap();
    assert_eq!((record.balance, record.fx_rate_usd), (7.25, Some(1.0)));
    let saved = rows(&h);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].platform, "honeygain");
    assert!(!saved[0].account_id.is_empty());
    assert_eq!(saved[0].created_at, "2026-11-02T12:00:00Z");
    // The same account maps to the same id on the next read.
    h.earnings.collect_service("honeygain").await.unwrap();
    let saved = rows(&h);
    assert_eq!(saved[0].account_id, saved[1].account_id);
    let events = h.events.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].0, EVENT_EARNINGS_CHANGED);
    assert_eq!(
        events[0].1,
        serde_json::json!({"platform":"honeygain","balance":7.25,"currency":"USD",
            "fxRateUsd":1.0,"createdAt":"2026-11-02T12:00:00Z"})
    );
}

#[tokio::test]
async fn a_token_balance_is_stamped_with_the_fresh_rate() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("mysterium", &map(&[("MYSTNODES_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("mysterium", ok("mysterium", 40.0, "MYST"));
    let record = h.earnings.collect_service("mysterium").await.unwrap();
    assert_eq!(record.fx_rate_usd, Some(0.25));
}

#[tokio::test]
async fn a_failed_read_is_kept_redacted_with_no_account() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    let leaked = ["abc", "123"].concat();
    h.collectors.answer(
        "honeygain",
        Err(ProviderError {
            message: format!("GET https://x/y?token={leaked}&page=2: 500"),
            kind: "transient".into(),
        }),
    );
    let record = h.earnings.collect_service("honeygain").await.unwrap();
    assert!(!record.error.contains(&leaked) && record.error.contains("page=2"));
    let saved = rows(&h);
    assert_eq!(saved.len(), 1);
    assert_eq!(
        (saved[0].currency.as_str(), saved[0].fx_rate_usd),
        ("USD", None)
    );
    assert!(saved[0].account_id.is_empty());
    assert_eq!(saved[0].error_kind, "transient");
}

/// The nodes of the first account are never shown under the second one.
#[tokio::test]
async fn a_detail_is_saved_with_its_balance_or_not_at_all() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let detail = |h: &Harness| -> Option<String> {
        h.desktop
            .with_store(|s| {
                let sql = "SELECT MAX(detail) FROM service_details WHERE slug='mysterium'";
                s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
            })
            .unwrap()
    };
    let of = |who: &str| {
        let answer = ok("mysterium", 40.0, "MYST").unwrap();
        Ok(Collected {
            detail: Some(format!("[\"{who}\"]")),
            ..answer
        })
    };
    let first = map(&[("MYSTNODES_EMAIL", "first@example.com")]);
    let second = map(&[("MYSTNODES_EMAIL", "second@example.com")]);
    h.earnings.save_credentials("mysterium", &first).unwrap();
    h.collectors.answer("mysterium", of("first"));
    let (earnings, login) = (Arc::downgrade(&h.earnings), second.clone());
    *h.collectors.during.lock().unwrap() = Some(Box::new(move |_| {
        let earnings = earnings.upgrade().unwrap();
        earnings.save_credentials("mysterium", &login).unwrap();
    }));
    let late = h.earnings.collect_service("mysterium").await;
    assert_eq!(late.unwrap_err(), ERR_BALANCE_ACCOUNT_CHANGED);
    assert_eq!(detail(&h), None);

    *h.collectors.during.lock().unwrap() = None;
    h.collectors.answer("mysterium", of("second"));
    h.earnings.collect_service("mysterium").await.unwrap();
    assert_eq!(detail(&h).as_deref(), Some("[\"second\"]"));
}

#[tokio::test]
async fn settings_changed_during_the_read_save_nothing() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 1.0, "USD"));
    let earnings = Arc::clone(&h.earnings);
    *h.collectors.during.lock().unwrap() = Some(Box::new(move |_| {
        earnings
            .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "b@example.com")]))
            .unwrap();
    }));
    let err = h.earnings.collect_service("honeygain").await.unwrap_err();
    assert_eq!(err, ERR_BALANCE_ACCOUNT_CHANGED);
    assert!(rows(&h).is_empty());
    assert!(collector_errors(&h).is_empty());
    assert!(h.events.events().is_empty());
}

#[tokio::test]
async fn collect_all_reads_each_supported_service_once_and_counts() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.earnings
        .save_credentials("earnapp", &map(&[("EARNAPP_OAUTH_TOKEN", "fixture")]))
        .unwrap();
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                     VALUES('honeygain', 'c1', 'cashpilot-honeygain', 'img', 'running', 'existing-docker', '', '')",
                    [],
                )?;
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
    // earnapp has no collector here: it is skipped, not read as an error.
    h.collectors
        .answer("honeygain", ok("honeygain", 3.0, "USD"));
    h.earnings.collect_all(h.desktop.cancellation_token()).await;
    let calls: Vec<String> = h.collectors.calls().into_iter().map(|c| c.0).collect();
    assert_eq!(calls, ["honeygain"]);
    assert_eq!(rows(&h).len(), 1);
    assert_eq!(
        h.events.events(),
        [(EVENT_EARNINGS_CHANGED.to_owned(), serde_json::json!(1))]
    );
    assert!(collector_errors(&h).is_empty());
}

#[tokio::test]
async fn a_cycle_that_reads_nothing_says_nothing() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings.collect_all(h.desktop.cancellation_token()).await;
    assert!(h.events.events().is_empty());
}

#[tokio::test]
async fn post_deploy_collect_runs_once_and_stops_for_good() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 2.0, "USD"));
    h.earnings.start_post_deploy_collect("honeygain");
    h.earnings.stop_post_deploy().await;
    let after_first = rows(&h).len();
    assert!(after_first <= 1);
    h.earnings.start_post_deploy_collect("honeygain");
    h.earnings.stop_post_deploy().await;
    assert_eq!(rows(&h).len(), after_first, "a stopped app started a read");
}

#[test]
fn url_secrets_are_redacted_and_the_rest_kept() {
    let got = redact_url_secrets("https://x/y?token=abc123&page=2");
    assert_eq!(got, "https://x/y?token=REDACTED&page=2");
    assert_eq!(redact_url_secrets("could not sign in"), "could not sign in");
    assert_eq!(
        redact_url_secrets("POST /accounts:signInWithPassword failed"),
        "POST /accounts:signInWithPassword failed"
    );
}

#[test]
fn a_login_goes_from_a_text_also_when_it_is_quoted() {
    let login = ["pass", "\"wo\\rd"].concat();
    let creds = map(&[("SECRET", &login)]);
    for said in [
        login.clone(),
        serde_json::json!(login).to_string(),
        format!("{login:?}"),
    ] {
        let got = scrub_credentials(&format!("bad value {said} here"), &creds);
        assert!(!got.contains("wo") && got.contains("REDACTED"), "{got}");
        assert!(
            got.starts_with("bad value ") && got.ends_with(" here"),
            "{got}"
        );
    }
}

#[test]
fn account_selectors_follow_gos_fields() {
    assert_eq!(
        account_selector("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")])),
        "a@example.com"
    );
    assert_eq!(
        account_selector(
            "storj",
            &map(&[("STORJ_API_URL", "http://b:1/, http://a:1")])
        ),
        "http://a:1,http://b:1"
    );
    assert_eq!(
        account_selector("storj", &BTreeMap::new()),
        "http://localhost:14002"
    );
    assert_eq!(
        account_selector("anyone-protocol", &map(&[("ANYONE_FINGERPRINTS", "B, A")])),
        "A,B"
    );
}

/// The other process (the window or the helper) saves a join to `config.json`.
fn join_on_disk(dir: &std::path::Path) {
    let path = dir.join(cashpilot_desktop_runtime::config::CONFIG_FILE);
    let mut cfg: serde_json::Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    cfg["mode"] = "follower".into();
    cfg["upstreamUrl"] = "https://club.example.com/".into();
    std::fs::write(&path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

/// Go `refreshConfig` (`app.go:2138, 2201, 2265`, `reminders_app.go:41`): a
/// join saved on disk between two calls holds on the next one, with no restart.
#[tokio::test]
async fn a_join_saved_on_disk_between_calls_stops_collection() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 3.0, "USD"));
    h.earnings.collect_service("honeygain").await.unwrap();
    assert!(!h.earnings.get_reminders().unwrap().joined);

    join_on_disk(dir.path());

    assert_eq!(
        h.earnings.collect_service("honeygain").await.unwrap_err(),
        ERR_JOINED_NO_COLLECT
    );
    h.earnings.collect_all(h.desktop.cancellation_token()).await;
    assert_eq!(h.collectors.calls().len(), 1, "no read after the join");
    assert_eq!(rows(&h).len(), 1);
    let view = h.earnings.get_reminders().unwrap();
    assert!(view.joined);
    assert_eq!(view.server_url, "https://club.example.com");
}

/// Go keeps the config it holds when `config.json` cannot be read
/// (`mode.go:35-42`): a missing file between two calls leaves a follower one.
#[tokio::test]
async fn a_missing_config_file_keeps_the_join() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 3.0, "USD"));
    join_on_disk(dir.path());
    assert_eq!(
        h.earnings.collect_service("honeygain").await.unwrap_err(),
        ERR_JOINED_NO_COLLECT
    );
    std::fs::remove_file(
        dir.path()
            .join(cashpilot_desktop_runtime::config::CONFIG_FILE),
    )
    .unwrap();
    assert_eq!(
        h.earnings.collect_service("honeygain").await.unwrap_err(),
        ERR_JOINED_NO_COLLECT
    );
    h.earnings.collect_all(h.desktop.cancellation_token()).await;
    assert!(h.collectors.calls().is_empty());
    assert!(h.earnings.get_reminders().unwrap().joined);
}

/// An app with a saved login and an interval of 17 minutes. It joined, and it knows that.
fn joined_with_17_minutes(dir: &TempDir) -> Harness {
    let h = app(dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 3.0, "USD"));
    join_on_disk(dir.path());
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_FILE);
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cfg["collectIntervalMinutes"] = 17.into();
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    h.desktop.reload_config().unwrap();
    h
}

/// Every way to a balance: the loop, one service after its deploy, and on demand.
async fn read_in_every_way(h: &Harness) -> Result<(), String> {
    h.earnings.start_post_deploy_collect("honeygain");
    let ((), on_demand) = tokio::join!(
        h.earnings.collect_all(h.desktop.cancellation_token()),
        h.earnings.collect_service("honeygain"),
    );
    h.earnings.stop_post_deploy().await;
    on_demand.map(|_| ())
}

const SEVENTEEN: std::time::Duration = std::time::Duration::from_secs(17 * 60);

/// Another process can hold config.json.lock for a while. The other tasks go on, and no balance
/// is read, because what it saves can be a join.
#[test]
fn a_held_config_lock_reads_no_balance_and_keeps_the_interval() {
    let dir = TempDir::new().unwrap();
    let h = joined_with_17_minutes(&dir);
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE);
    let (held, ready) = std::sync::mpsc::channel();
    let (alive, is_alive) = std::sync::mpsc::channel::<()>();
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        let lock = std::fs::File::create(path).unwrap();
        lock.lock().unwrap();
        held.send(()).unwrap();
        // It lets go after a time, so that a worker that waits for it comes to an end.
        let went_on = is_alive.recv_timeout(std::time::Duration::from_secs(8));
        let ended = is_done.recv_timeout(std::time::Duration::from_secs(60));
        (went_on.is_ok(), ended.is_ok())
    });
    ready.recv().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (interval, readers, answer) = rt.block_on(async {
        let interval = h.earnings.collect_interval();
        let readers = h.earnings.balance_readers();
        let (answer, ()) = tokio::join!(read_in_every_way(&h), async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _ = alive.send(());
        });
        (interval, readers, answer)
    });
    let _ = done.send(());
    assert_eq!(
        other.join().unwrap(),
        (true, true),
        "a task waited for the lock on the worker"
    );
    assert_eq!(interval, SEVENTEEN);
    assert_eq!(readers, [""; 0]);
    assert_eq!(answer, Err(ERR_SETTINGS_LOCKED.to_owned()));
    assert!(h.collectors.calls().is_empty());
}

/// This app does not know the join yet: the other process still has the settings locked.
#[tokio::test]
async fn a_join_that_is_being_saved_stops_the_reading_of_balances() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .save_credentials("honeygain", &map(&[("HONEYGAIN_EMAIL", "a@example.com")]))
        .unwrap();
    h.collectors
        .answer("honeygain", ok("honeygain", 3.0, "USD"));
    let lock = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE);
    let held = std::fs::File::create(lock).unwrap();
    held.lock().unwrap();
    assert_eq!(
        read_in_every_way(&h).await,
        Err(ERR_SETTINGS_LOCKED.to_owned())
    );
    assert!(h.collectors.calls().is_empty());

    // It was no join after all.
    held.unlock().unwrap();
    read_in_every_way(&h).await.unwrap();
    assert!(!h.collectors.calls().is_empty());
}

/// The same when the lock cannot be taken at all: here a folder has its name.
#[tokio::test]
async fn settings_that_cannot_be_locked_change_neither_the_join_nor_the_interval() {
    let dir = TempDir::new().unwrap();
    let h = joined_with_17_minutes(&dir);
    let lock = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE);
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    assert!(h.desktop.reload_config().is_err());
    assert_eq!(
        read_in_every_way(&h).await,
        Err(ERR_JOINED_NO_COLLECT.to_owned())
    );
    assert!(h.collectors.calls().is_empty());
    assert_eq!(h.earnings.balance_readers(), [""; 0]);
    assert_eq!(h.earnings.collect_interval(), SEVENTEEN);
}

/// Go `GetAppState` reads the saved config again before it answers
/// (`app.go:803-815`, `reminders_app.go:40-45`).
#[tokio::test]
async fn a_join_saved_on_disk_shows_in_the_app_state() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let before = h.earnings.get_app_state().await.unwrap();
    assert!(!before.reminders.joined);

    join_on_disk(dir.path());

    let after = h.earnings.get_app_state().await.unwrap();
    assert!(after.reminders.joined);
    assert_eq!(after.reminders.server_url, "https://club.example.com");
    assert!(after.reminders.items.is_empty());
    let plain = h.desktop.get_app_state().await.unwrap();
    assert!(plain.reminders.joined);
}

/// Go reloads the config under an in-process mutex only
/// (`internal/config/config.go:405-458`), so another process holding
/// config.json.lock must not stall the async worker: the wait runs off it and
/// ends when the app stops.
#[test]
fn app_state_does_not_wait_on_the_worker_for_a_held_config_lock() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(
            dir.path()
                .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE),
        )
        .unwrap();
    held.lock().unwrap();
    let earnings = Arc::clone(&h.earnings);
    let desktop = Arc::clone(&h.desktop);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                desktop.cancel();
            });
            let _ = earnings.get_app_state().await;
        });
        let _ = tx.send(());
    });
    let done = rx.recv_timeout(std::time::Duration::from_secs(10));
    drop(held);
    assert!(
        done.is_ok(),
        "GetAppState held the async worker on another process's config lock"
    );
}

/// The window gives up after 45 seconds and asks again at the next refresh. A wait that went
/// on would add one thread each time. And settings that nobody could read are not shown.
#[test]
fn a_config_lock_that_stays_held_ends_the_read_of_the_state() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let lock = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE);
    let held = std::fs::File::create(lock).unwrap();
    held.lock().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // Two of these waits fit into the 45 seconds.
    let limit = std::time::Duration::from_secs(22);
    let (window, earnings) = rt.block_on(async {
        tokio::join!(
            tokio::time::timeout(limit, h.desktop.get_app_state()),
            tokio::time::timeout(limit, h.earnings.get_app_state()),
        )
    });
    held.unlock().unwrap();
    let locked = cashpilot_desktop_app::ERR_SETTINGS_LOCKED;
    for (who, answer) in [("the window", window), ("the earnings", earnings)] {
        let answer = answer.unwrap_or_else(|_| panic!("{who}: the read still waits"));
        assert_eq!(answer.map(|_| ()), Err(locked.to_owned()), "{who}");
    }
    assert!(rt.block_on(h.earnings.get_app_state()).is_ok());
}

/// Two readers for two services of the same shape: the provider of one ended it.
fn with_an_ended_service(dir: &TempDir) -> Harness {
    let ended = ServiceMeta {
        name: "Made Up".into(),
        status: "dead".into(),
        ..svc("mysterium")
    };
    let h = started(
        dir.path(),
        vec![svc("honeygain"), ended],
        NOW_MS,
        &[("MYST", 0.25)],
        &[],
    );
    for (slug, key) in [
        ("honeygain", "HONEYGAIN_EMAIL"),
        ("mysterium", "MYSTNODES_EMAIL"),
    ] {
        h.desktop
            .save_credentials(slug, &map(&[(key, "a@example.com")]))
            .unwrap();
        h.collectors.answer(slug, ok(slug, 7.25, "USD"));
    }
    h
}

#[tokio::test]
async fn a_service_that_ended_is_never_asked_for_a_balance() {
    let dir = TempDir::new().unwrap();
    let h = with_an_ended_service(&dir);
    assert!(h.earnings.collects("honeygain") && !h.earnings.collects("mysterium"));

    h.earnings.collect_all(Default::default()).await;
    let refused = h.earnings.collect_service("mysterium").await.unwrap_err();
    assert!(refused.starts_with("Made Up has discontinued this service"));
    let saved = h.desktop.get_credentials("mysterium").unwrap();
    let direct = h
        .earnings
        .collect_saved("mysterium", &saved, Default::default());
    let refused = direct.await.unwrap_err().to_string();
    assert!(refused.starts_with("Made Up has discontinued this service"));
    h.earnings.start_post_deploy_collect("mysterium");
    h.earnings.start_post_deploy_collect("honeygain");
    // It waits for the reads that have started.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    h.earnings.stop_post_deploy().await;

    let asked: Vec<String> = h.collectors.calls().into_iter().map(|c| c.0).collect();
    assert_eq!(asked, ["honeygain", "honeygain"]);
    assert!(rows(&h).iter().all(|r| r.platform == "honeygain"));
    assert_eq!(collector_errors(&h), [""; 0]);
}
