//! The balances are read from the start of the app to its end.

mod support;

use cashpilot_desktop_app::{BoxFuture, DesktopApp};
use cashpilot_desktop_earnings::RateSource;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::docker::FakeDocker;
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Handle;

const POOL: &str = "supportxmr";

/// A pool that counts who asks it, and answers with a balance only while `open`.
struct Pool {
    base: String,
    asked: Arc<AtomicUsize>,
    open: tokio::sync::watch::Sender<bool>,
}

impl Pool {
    async fn new() -> Self {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", port.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let (open, is_open) = tokio::sync::watch::channel(true);
        let count = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = port.accept().await {
                let (count, mut is_open) = (Arc::clone(&count), is_open.clone());
                tokio::spawn(async move {
                    let (mut request, mut part) = (Vec::new(), [0; 1024]);
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut part).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                            _ => return,
                        }
                    }
                    count.fetch_add(1, Ordering::SeqCst);
                    if is_open.wait_for(|open| *open).await.is_err() {
                        return;
                    }
                    let body = json!({
                        "amtDue": 2_500_000_000_000_u64, "amtPaid": 0, "lastHash": 1_796_000_000,
                        "totalHashes": 9, "txnCount": 0,
                    });
                    let body = body.to_string();
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        Self { base, asked, open }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

fn address() -> BTreeMap<String, String> {
    let address = format!("4{}", "A".repeat(94));
    [("SUPPORTXMR_ADDRESS".to_owned(), address)].into()
}

fn rows(dir: &Path, what: &str) -> i64 {
    let count = format!("SELECT COUNT(*) FROM {what}");
    db(dir).query_row(&count, [], |r| r.get(0)).unwrap()
}

/// An app that was used before: a login, a service here, and two readings from years ago.
async fn used_before(docker: &FakeDocker, dir: &Path) {
    let app = start(docker, dir, false);
    let done = app.save_credentials(POOL, &address());
    done.unwrap();
    let old = |tx: &rusqlite::Transaction<'_>| {
        tx.execute_batch(
            "INSERT INTO earnings(platform, account_id, balance, currency, created_at)
             VALUES ('expired', 'a', 1, 'USD', '2020-01-01T00:00:00Z'),
                    ('expired', 'a', 2, 'USD', '2020-02-01T00:00:00Z');
             INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
             VALUES ('other', 'c', 'cashpilot-other', 'example/other:1', 'running', 'docker', '', '');",
        )
    };
    app.with_store_mut(|s| s.write(|tx| Ok(old(tx)?)))
        .unwrap()
        .unwrap();
    app.close().await;
}

fn open_with(docker: &FakeDocker, dir: &Path, pool: &Pool, rates: Arc<dyn RateSource>) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.providers = asked_at(&pool.base);
    parts.providers.rates = rates;
    let app = with_parts(parts);
    let opts = options(dir, false);
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// Counts the questions.
#[derive(Default)]
struct Rates(AtomicUsize);

impl RateSource for Rates {
    fn get(&self, _: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("no rates here".to_owned()) })
    }
}

/// At the start and after a new interval, and nothing old is deleted by it.
#[tokio::test]
async fn balances_are_read_at_the_start_and_after_a_new_interval() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    used_before(&docker, dir.path()).await;
    let (pool, rates) = (Pool::new().await, Arc::new(Rates::default()));
    let app = open_with(&docker, dir.path(), &pool, Arc::clone(&rates) as _);
    let read = format!("earnings WHERE platform = '{POOL}' AND balance = 2.5 AND error = ''");
    until("a balance", || rows(dir.path(), &read) == 1).await;
    until("a question for the rates", || {
        rates.0.load(Ordering::SeqCst) > 0
    })
    .await;
    // The steps after it ran too.
    let health = "runtime_events WHERE slug = 'other' AND event LIKE 'health_%'";
    until("a look at the service", || rows(dir.path(), health) == 1).await;

    let minutes = [("collectIntervalMinutes".to_owned(), "17".to_owned())];
    app.save_settings(&minutes.into()).await.unwrap();
    let interval = app.desktop.earnings.collect_interval();
    assert_eq!(interval, std::time::Duration::from_secs(17 * 60));
    until("a second balance", || rows(dir.path(), &read) == 2).await;
    until("a second look", || rows(dir.path(), health) == 2).await;
    app.close().await;
    assert_eq!(rows(dir.path(), "earnings WHERE platform = 'expired'"), 2);
}

/// The window and the helper take turns, and each turn is a start. A provider is asked again only
/// when its time has come.
#[tokio::test]
async fn a_new_start_asks_only_for_the_balances_that_are_due() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    used_before(&docker, dir.path()).await;
    let pool = Pool::new().await;
    let read = format!("earnings WHERE platform = '{POOL}' AND balance = 2.5 AND error = ''");
    let health = "runtime_events WHERE slug = 'other' AND event LIKE 'health_%'";
    for start in 1..=3 {
        let app = open_with(&docker, dir.path(), &pool, Arc::new(Rates::default()));
        // The last step of a round.
        until("a round", || rows(dir.path(), health) == start).await;
        app.close().await;
        assert_eq!(pool.asked(), 1, "start {start}");
        assert_eq!(rows(dir.path(), &read), 1, "start {start}");
    }
    // The last question is older than the interval.
    let old = format!(
        "UPDATE earnings SET created_at = '2026-01-01T00:00:00Z' WHERE platform = '{POOL}'"
    );
    db(dir.path()).execute(&old, []).unwrap();
    let app = open_with(&docker, dir.path(), &pool, Arc::new(Rates::default()));
    until("a new balance", || rows(dir.path(), &read) == 2).await;
    app.close().await;
    assert_eq!(pool.asked(), 2);
}

/// A provider that does not answer does not hold the end of the app, and nothing is written about
/// it. The app that closed asks nobody any more.
#[tokio::test]
async fn closing_ends_a_read_that_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    used_before(&docker, dir.path()).await;
    let pool = Pool::new().await;
    pool.open.send_replace(false);
    let app = open_with(&docker, dir.path(), &pool, Arc::new(Rates::default()));
    until("a question", || pool.asked() == 1).await;
    let began = std::time::Instant::now();
    app.close().await;
    assert!(began.elapsed() < cashpilot_desktop_app::SHUTDOWN_WAIT);
    assert_eq!(
        rows(dir.path(), &format!("earnings WHERE platform = '{POOL}'")),
        0
    );
    app.desktop.earnings.start_scheduler();
    let desktop: &DesktopApp = &app;
    assert!(desktop.running().begin().is_err());
    assert_eq!(pool.asked(), 1);
}
