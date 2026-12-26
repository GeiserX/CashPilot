//! The job of the IP checks in the running app, and what the window reads of it.

mod support;

use cashpilot_desktop_activity::IpGeo;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_fence::ipquality_job::{IpqEngine, NetworkTable, try_file_lock};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::preflight::{VERDICT_CHECK_YOURSELF, VERDICT_REDUCED};
use cashpilot_desktop_start::ip_checks::{IpChecks, IpSources};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant, SystemTime};
use support::docker::FakeDocker;
use support::*;
use tokio::sync::{Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

/// The looks of a process exclude each other, so these tests take turns.
static TURN: Mutex<()> = Mutex::const_new(());
const LONG_WAIT: Duration = Duration::from_secs(3600);
const SHORT: Duration = Duration::from_millis(20);

/// Lists that are always due, and that fail.
#[derive(Default)]
struct Lists {
    downloads: AtomicUsize,
    stopped: AtomicUsize,
    /// A download goes on until it is stopped.
    slow: AtomicBool,
    networks: AtomicUsize,
}

impl Lists {
    fn downloads(&self) -> usize {
        self.downloads.load(SeqCst)
    }
}

struct Of(Arc<Lists>);

impl IpqEngine for Of {
    fn due(&self) -> Vec<String> {
        vec!["tor".to_owned()]
    }

    fn refresh<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        _: &'a [String],
    ) -> BoxFuture<'a, (BTreeMap<String, String>, Option<String>)> {
        Box::pin(async move {
            self.0.downloads.fetch_add(1, SeqCst);
            if self.0.slow.load(SeqCst) {
                cancel.cancelled().await;
                self.0.stopped.fetch_add(1, SeqCst);
            }
            let failed = ("tor".to_owned(), "HTTP 503".to_owned());
            (BTreeMap::from([failed]), None)
        })
    }
}

impl NetworkTable for Of {
    fn needs_refresh(&self) -> bool {
        true
    }

    fn refresh<'a>(&'a self, _: &'a CancellationToken) -> BoxFuture<'a, Result<(), String>> {
        self.0.networks.fetch_add(1, SeqCst);
        Box::pin(async { Err("HTTP 503".to_owned()) })
    }
}

struct Running {
    docker: FakeDocker,
    app: Started,
    lists: Arc<Lists>,
    _turn: MutexGuard<'static, ()>,
}

async fn started(dir: &Path, saved: &str, first: Duration, every: Duration, slow: bool) -> Running {
    let turn = TURN.lock().await;
    // With an identity this version opens the folder.
    ClientIdentity::load_or_init(dir, None).unwrap();
    let config = json!({ "ipChecks": saved });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    docker.add("cashpilot-earner", "earner", "exited", json!({}));
    let lists = Arc::new(Lists::default());
    lists.slow.store(slow, SeqCst);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let of = Arc::clone(&lists);
    parts.ip_checks = IpChecks {
        sources: Some(Arc::new(move |_| IpSources {
            lists: Arc::new(Of(Arc::clone(&of))),
            networks: Arc::new(Of(Arc::clone(&of))),
        })),
        first,
        every,
    };
    let app = with_parts(parts);
    let on = tokio::runtime::Handle::current();
    app.desktop
        .start(options(dir, false), &on, &a_turn())
        .unwrap();
    Running {
        docker,
        app,
        lists,
        _turn: turn,
    }
}

impl Running {
    async fn turn(&self, to: &str) {
        let values = BTreeMap::from([("ipChecks".to_owned(), to.to_owned())]);
        let saved = self.app.save_settings(&values).await.unwrap();
        assert_eq!(saved.ip_checks.mode, to);
    }

    async fn downloads(&self, n: usize) {
        until("the download", || self.lists.downloads() >= n).await;
    }
}

/// The checks are on when nothing is saved. A list that fails is asked for again later, and a
/// service starts while a download runs.
#[tokio::test]
async fn the_lists_are_looked_at_again_and_again_and_hold_nothing_up() {
    let dir = tempfile::tempdir().unwrap();
    let on = started(dir.path(), "", SHORT, SHORT, false).await;
    on.downloads(3).await;
    assert!(on.lists.networks.load(SeqCst) > 0, "no network table");
    on.lists.slow.store(true, SeqCst);
    let seen = on.lists.downloads();
    on.downloads(seen + 1).await;
    on.app.in_order().await;
    let services = &on.app.desktop.services;
    services.start_service("earner").await.unwrap();
    assert_eq!(on.docker.status("cashpilot-earner").unwrap(), "running");
    assert_eq!(on.lists.stopped.load(SeqCst), 0, "the download had ended");
    assert_eq!(on.app.events.errors(), [""; 0]);
    on.app.close().await;
}

/// Off: nothing is downloaded. Turned on, it looks at once. Turned off, the download ends.
#[tokio::test]
async fn the_switch_works_while_the_app_runs() {
    let dir = tempfile::tempdir().unwrap();
    let on = started(dir.path(), "off", SHORT, SHORT, true).await;
    tokio::time::sleep(SHORT * 10).await;
    assert_eq!(on.lists.downloads(), 0, "it was off");
    on.app.close().await;
    drop(on);

    let on = started(dir.path(), "off", LONG_WAIT, LONG_WAIT, true).await;
    on.turn("local").await;
    on.downloads(1).await;
    on.turn("off").await;
    until("its end", || on.lists.stopped.load(SeqCst) == 1).await;
    assert_eq!(on.lists.networks.load(SeqCst), 0, "it went on after that");
    on.turn("local").await;
    on.downloads(2).await;
    on.app.close().await;
}

/// The other process of this folder downloads now, so this one does not.
#[tokio::test]
async fn no_second_run_is_beside_the_one_of_another_process() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let other = try_file_lock(&dir.path().join("data/ipquality.lock")).unwrap();
    let on = started(dir.path(), "local", SHORT, SHORT, false).await;
    tokio::time::sleep(SHORT * 10).await;
    assert_eq!(on.lists.downloads(), 0);
    drop(other);
    on.downloads(1).await;
    on.app.close().await;
}

/// Closing ends the download, and waits until it has ended.
#[tokio::test]
async fn the_app_closes_during_a_download() {
    let dir = tempfile::tempdir().unwrap();
    let on = started(dir.path(), "local", SHORT, SHORT, true).await;
    on.downloads(1).await;
    assert!(
        on.app.running().count() > 0,
        "a close would not wait for it"
    );
    let began = Instant::now();
    on.app.close().await;
    assert!(began.elapsed() < Duration::from_secs(5), "it waited");
    assert_eq!(on.lists.stopped.load(SeqCst), 1);
    assert_eq!(on.app.running().count(), 0);
    tokio::time::sleep(SHORT * 5).await;
    assert_eq!(on.lists.downloads(), 1, "it began again");
}

/// The address that the LAN fence found, with its network, and the table in the settings.
#[tokio::test]
async fn the_window_reads_the_line_and_the_network_table() {
    const OWN: &str = "203.0.113.7";
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.lookup = || Box::pin(async { OWN.to_owned() });
    let app = with_parts(parts);
    let on = tokio::runtime::Handle::current();
    let opts = options(dir.path(), false);
    app.desktop.start(opts, &on, &a_turn()).unwrap();
    let line = || app.desktop.fleet.get_fleet_state().unwrap().this_line;
    assert!(
        !app.get_settings_state()
            .unwrap()
            .ip_checks
            .networks
            .unwrap()
            .present
    );
    let table = IpGeo::new(dir.path().join("data"), "");
    let row = "203.0.113.0\t203.0.113.255\t64500\tZZ\tEXAMPLE-NET\n";
    table.build_with_limits(row.as_bytes(), 1, 10).unwrap();

    until("the own address", || line().is_some()).await;
    let shown = line().unwrap();
    assert_eq!(shown["ip"], OWN);
    assert_eq!(shown["asn"]["number"], 64500, "{shown}");
    let networks = app.get_settings_state().unwrap().ip_checks.networks;
    let networks = networks.unwrap();
    assert!(networks.present);
    assert_eq!(networks.rows, Some(1));
    let off = BTreeMap::from([("ipChecks".to_owned(), "off".to_owned())]);
    app.save_settings(&off).await.unwrap();
    assert_eq!(line().unwrap()["state"], "off");
    app.close().await;
}

/// A service that wants a home line.
const AT_HOME: &str = r#"
name: Home
slug: home
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
requirements:
  residential_ip: true
docker:
  image: example/home:1
"#;

/// The check before a deploy goes by what the lists say about the address now. An old list still
/// counts, and one that is missing says nothing.
#[tokio::test]
async fn the_check_before_a_deploy_uses_the_line_of_this_computer() {
    const OWN: &str = "203.0.113.7";
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.lookup = || Box::pin(async { OWN.to_owned() });
    let files = [("home.yml".into(), AT_HOME.as_bytes())];
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    let app = with_parts(parts);
    let on = tokio::runtime::Handle::current();
    let opts = options(dir.path(), false);
    app.desktop.start(opts, &on, &a_turn()).unwrap();
    let says = async |verdict: &str, words: &str| {
        let report = app.desktop.deploys.preflight("home").await.unwrap();
        assert_eq!(report.verdict, verdict, "{report:?}");
        assert!(!report.blocking);
        let said = &report.findings[0].message;
        assert!(said.contains(words), "{said}");
    };
    let nobody_knows = "cannot check what kind of connection";
    let line = || app.desktop.fleet.get_fleet_state().unwrap().this_line;
    until("the own address", || line().is_some()).await;
    says(VERDICT_CHECK_YOURSELF, nobody_knows).await;

    let table = IpGeo::new(dir.path().join("data"), "");
    let row = "203.0.113.0\t203.0.113.255\t64500\tZZ\tEXAMPLE-NET\n";
    table.build_with_limits(row.as_bytes(), 1, 10).unwrap();
    says(
        VERDICT_CHECK_YOURSELF,
        "(203.0.113.7) fair: on no datacentre",
    )
    .await;

    let list = dir.path().join("data/ipq-dc.sqlite");
    let both = format!("{:032x}", 0xffff_cb00_7107_u128);
    let db = rusqlite::Connection::open(&list).unwrap();
    db.execute_batch(
        "CREATE TABLE nets (start TEXT PRIMARY KEY, end TEXT NOT NULL);
         CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);
         INSERT INTO meta VALUES ('rows', '1')",
    )
    .unwrap();
    db.execute("INSERT INTO nets VALUES (?, ?)", [&both, &both])
        .unwrap();
    db.close().unwrap();
    let poor = "(203.0.113.7) poor: on a datacentre list.";
    says(VERDICT_REDUCED, poor).await;
    let long_ago = SystemTime::now() - Duration::from_secs(400 * 24 * 3600);
    let file = std::fs::File::options().write(true).open(&list).unwrap();
    file.set_modified(long_ago).unwrap();
    says(VERDICT_REDUCED, poor).await;

    let off = BTreeMap::from([("ipChecks".to_owned(), "off".to_owned())]);
    app.save_settings(&off).await.unwrap();
    says(VERDICT_CHECK_YOURSELF, nobody_knows).await;
    app.close().await;
}
