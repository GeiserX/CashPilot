#![allow(dead_code)]

pub mod docker;
pub mod first_start;

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_desktop_app::{
    AppEvent, BoxFuture, DesktopApp, Engines, EventSink, FakeFirewall, FakeKeychain,
    FakeServiceRegistrar, Keychain, SHUTDOWN_WAIT, StartupOptions,
};
use cashpilot_desktop_earnings::testing::NoRates;
use cashpilot_desktop_earnings::{LiveCollectorRegistry, reader_slugs};
use cashpilot_desktop_fence::setaside::FenceLock;
use cashpilot_desktop_fleet::miners::{MinerProbe, MinerSnapshot, MinerTarget};
use cashpilot_desktop_fleet::{FakeUpstreamTransport, LiveDeviceLinkRegistrar};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_desktop_runtime::turn::WorkTurn;
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_start::activity::ActivityParts;
use cashpilot_desktop_start::earnings::Providers;
use cashpilot_desktop_start::fleet::FleetParts;
use cashpilot_desktop_start::ip_checks::IpChecks;
use cashpilot_desktop_start::native::NativeParts;
use cashpilot_desktop_start::{Desktop, Parts};
use cashpilot_docker_engine::{DockerEngine, EndpointTarget, ResolveEnv, ResolvedEndpoint};
use docker::{FakeDocker, LONG};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

const EARNER: &str = r#"
name: Earner
slug: earner
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/earner:1
  traffic_stall:
    share: 0.05
    peer_min_mb_per_hour: 10
    hours: 12
"#;
const OTHER: &str = r#"
name: Other
slug: other
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/other:1
"#;
/// Runs only behind the filter of the LAN fence.
const GATED: &str = r#"
name: Gated
slug: gated
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/gated:1
  fence_gated: true
"#;

#[derive(Default)]
pub struct Events(pub Mutex<Vec<AppEvent>>);

impl EventSink for Events {
    fn emit(&self, event: AppEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    pub fn changed(&self) -> bool {
        let all = self.0.lock().unwrap();
        all.iter().any(|e| matches!(e, AppEvent::Changed))
    }

    /// The texts of the errors that were told.
    pub fn errors(&self) -> Vec<String> {
        let all = self.0.lock().unwrap();
        let texts = all.iter().filter_map(|e| match e {
            AppEvent::Error { error, .. } => Some(error.clone()),
            _ => None,
        });
        texts.collect()
    }

    pub fn said(&self) -> String {
        format!("{:?}", self.0.lock().unwrap())
    }
}

/// The same master key in each process, as from the keychain of this computer.
pub fn keychain() -> FakeKeychain {
    let keys = FakeKeychain::default();
    let key = Secret::new("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=".to_owned());
    keys.set("CashPilot Desktop", "credential-master-key", &key)
        .unwrap();
    keys
}

pub fn parts(port: u16, keychain: Arc<dyn Keychain>) -> Parts {
    let host = "127.0.0.1".to_owned();
    let endpoint = ResolvedEndpoint {
        given: format!("tcp://{host}:{port}"),
        target: EndpointTarget::Tcp {
            host,
            port,
            base_path: String::new(),
            tls: None,
        },
        context: String::new(),
        api_version: String::new(),
        named: true,
    };
    let engine = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
    let files = [("earner", EARNER), ("other", OTHER), ("gated", GATED)];
    let files = files.map(|(slug, text)| (PathBuf::from(format!("{slug}.yml")), text.as_bytes()));
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    assert_eq!(
        catalog.diagnostics().len(),
        0,
        "{:?}",
        catalog.diagnostics()
    );
    let others = Engines {
        keychain,
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        ..Engines::product()
    };
    fn nowhere() -> BoxFuture<'static, String> {
        Box::pin(async { String::new() })
    }
    Parts {
        engine,
        catalog: Arc::new(DesktopCatalogProvider::new(Arc::new(catalog))),
        others,
        lookup: nowhere,
        providers: asked_at("http://127.0.0.1:9"),
        fleet: fleet_at("http://127.0.0.1:9"),
        ip_checks: no_ip_lists(),
        native: NativeParts::product(),
        activity: no_network_table(),
        usage_every: Duration::from_secs(5 * 60),
        round: Duration::from_secs(30),
        each_round: |_, _| {},
    }
}

/// Give `parts` only the service `yml`, with `binary` as its program for this computer, `command` as
/// the arguments of that, and `env` as the variables that the catalog declares for it.
#[cfg(unix)]
pub fn only_program(
    parts: &mut Parts,
    slug: &str,
    yml: &str,
    binary: Value,
    command: &str,
    env: &Value,
) {
    let file = format!("{slug}.yml");
    let files = [(PathBuf::from(&file), yml.as_bytes())];
    let rules = include_bytes!("../../../../../services/_ratings.yml");
    let catalog = cashpilot_catalog::Catalog::load_entries(files, Some(rules)).unwrap();
    assert!(
        catalog.diagnostics().is_empty(),
        "{:?}",
        catalog.diagnostics()
    );
    let overlay = tempfile::tempdir().unwrap();
    // JSON is YAML too.
    let native = json!({"native": {"binaries": [binary], "command": command, "env": env}});
    std::fs::write(overlay.path().join(file), native.to_string()).unwrap();
    let overlay = cashpilot_desktop_earnings::DesktopOverlay::load(overlay.path(), &catalog);
    let catalog = DesktopCatalogProvider::with_overlay(Arc::new(catalog), overlay.unwrap());
    parts.catalog = Arc::new(catalog);
}

/// No table is downloaded.
pub fn no_network_table() -> ActivityParts {
    ActivityParts {
        networks: String::new(),
        ..ActivityParts::product()
    }
}

/// No list is downloaded.
pub fn no_ip_lists() -> IpChecks {
    IpChecks {
        sources: None,
        ..IpChecks::product()
    }
}

/// No server, no miner, and each provider that knows devices is asked at `base`. The port for the
/// devices is a free one, so that many tests can run at a time.
pub fn fleet_at(base: &str) -> FleetParts {
    FleetParts {
        upstream: Arc::new(FakeUpstreamTransport::default()),
        miners: Arc::new(NoMiners),
        links: LiveDeviceLinkRegistrar::new(
            HttpClient::default(),
            EndpointOverrides::new().with_base("proxyrack", base),
        ),
        listen: |address, _| std::net::TcpListener::bind((address, 0)),
        version: "4.0.0-test",
        ..FleetParts::product()
    }
}

struct NoMiners;

impl MinerProbe for NoMiners {
    fn read_all<'a>(
        &'a self,
        _: &'a [MinerTarget],
        _: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async { MinerSnapshot::default() })
    }
}

/// Each provider of a balance is asked at `base`, and nobody for a rate.
pub fn asked_at(base: &str) -> Providers {
    let all = reader_slugs().into_iter();
    let all = all.fold(EndpointOverrides::new(), |o, slug| o.with_base(slug, base));
    Providers {
        balances: LiveCollectorRegistry::new(HttpClient::default(), all),
        rates: Arc::new(NoRates),
        node: base.to_owned(),
    }
}

/// The app on `docker`, with its data in `dir`.
pub struct Started {
    pub desktop: Desktop,
    pub events: Arc<Events>,
}

impl std::ops::Deref for Started {
    type Target = DesktopApp;
    fn deref(&self) -> &DesktopApp {
        &self.desktop.app
    }
}

pub fn put_together(port: u16) -> Started {
    with_parts(parts(port, Arc::new(keychain())))
}

pub fn with_parts(parts: Parts) -> Started {
    let events = Arc::new(Events::default());
    let desktop = Desktop::new(parts, events.clone());
    Started { desktop, events }
}

pub fn options(dir: &Path, proxied_only: bool) -> StartupOptions {
    let mut opts = StartupOptions::new(dir);
    opts.other_accounts = |_| None;
    if proxied_only {
        let name = "CASHPILOT_PROXIED_ONLY".to_owned();
        opts.env.insert(name, "true".to_owned());
    }
    opts
}

/// A turn for an app that has its folder to itself in the test, or shares it on purpose.
pub fn a_turn() -> WorkTurn {
    let dir = tempfile::tempdir().unwrap();
    WorkTurn::for_window(dir.path(), Duration::ZERO, &|| false).unwrap()
}

pub fn start(docker: &FakeDocker, dir: &Path, proxied_only: bool) -> Started {
    let app = put_together(docker.port);
    let opts = options(dir, proxied_only);
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// The next round comes at once. Moving the clock of a test instead would end a request that is
/// still open at the fake Docker.
pub fn start_quick(docker: &FakeDocker, dir: &Path, proxied_only: bool) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.round = Duration::from_millis(50);
    let app = with_parts(parts);
    let opts = options(dir, proxied_only);
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app
}

impl Started {
    /// Wait until the first round is over, and something can be started.
    pub async fn in_order(&self) {
        until("the end of the first round", || self.events.changed()).await;
    }

    /// Wait until the first check of the fence put the filter in place and is over. It says
    /// "applied" before it starts what waits for the filter, and it has the lock of the fence
    /// until its end. So this waits for that lock, and does not check anything itself.
    pub async fn filtered(&self) {
        let late = Instant::now() + LONG;
        let fence = &self.engines().lan_fence;
        while fence.status(CancellationToken::new()).await.state != "applied" {
            assert!(Instant::now() < late, "no filter");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let lock = FenceLock::new(self.slug_locker().clone());
        let over = lock.lock(LONG, &CancellationToken::new()).await;
        assert!(over.unwrap().is_some(), "the first check has no end");
    }

    /// Close the app while Docker holds back `what`, which `work` waits for. The work ends while
    /// the shutdown still waits for it. Answers what it said. Nobody is shown an error: nothing is wrong.
    pub async fn closes_during<T>(
        &self,
        docker: &FakeDocker,
        what: &str,
        work: tokio::task::JoinHandle<T>,
    ) -> T {
        docker.arrived(what).await;
        self.events.0.lock().unwrap().clear();
        let release = async {
            self.cancellation_token().cancelled().await;
            let late = tokio::time::timeout(SHUTDOWN_WAIT, work).await;
            docker.let_go(what);
            late.expect("it waits on").unwrap()
        };
        let ((), said) = tokio::join!(self.close(), release);
        assert_eq!(self.events.errors(), [""; 0]);
        said
    }

    /// What the bell of the window shows.
    pub async fn bell(&self) -> String {
        let mut state = self.get_app_state().await.unwrap();
        self.desktop.fill_stalls(&mut state).unwrap();
        format!("{:?}", state.notifications)
    }

    /// Wait until the bell shows `text`.
    pub async fn bell_with(&self, text: &str) {
        let late = Instant::now() + LONG;
        loop {
            let bell = self.bell().await;
            if bell.contains(text) {
                return;
            }
            assert!(Instant::now() < late, "no {text:?} in the bell: {bell}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Wait until the bell no longer shows `text`.
    pub async fn bell_without(&self, text: &str) {
        let late = Instant::now() + LONG;
        while self.bell().await.contains(text) {
            assert!(Instant::now() < late, "{text:?} stays in the bell");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn close(&self) {
        let app = Arc::clone(&self.desktop.app);
        let closed = tokio::task::spawn_blocking(move || app.shutdown()).await;
        closed.unwrap().unwrap();
    }
}

/// Shown when a test fails.
impl Drop for Started {
    fn drop(&mut self) {
        eprintln!("the user read: {}", self.events.said());
    }
}

pub async fn until(what: &str, is: impl Fn() -> bool) {
    let late = Instant::now() + LONG;
    while !is() {
        assert!(Instant::now() < late, "no {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub fn db(dir: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(dir.join("data/cashpilot-desktop.db")).unwrap()
}

pub const BUSY: &str = "cashpilot-earner";
pub const SILENT: &str = "cashpilot-earner-2";

/// Two copies of one service that have run for longer than its alert waits. [`BUSY`] sent 100 MB
/// an hour, and [`SILENT`] almost nothing. The hour that runs now is there too, so that the test
/// may go on into the next one.
pub fn a_silent_copy(docker: &FakeDocker, dir: &Path) {
    docker.add(BUSY, "earner", "running", json!({}));
    let second = json!({"Labels": {"cashpilot.instance": "2"}});
    docker.add(SILENT, "earner", "running", second);
    let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
    for back in 0..14 {
        add_usage(dir, BUSY, hour - back * 3600, 100_000_000);
        add_usage(dir, SILENT, hour - back * 3600, 1_000);
    }
}

/// A whole hour in which `container`, a copy of the service "earner", sent `sent` bytes.
pub fn add_usage(dir: &Path, container: &str, hour: i64, sent: i64) {
    let row = "INSERT OR REPLACE INTO usage_hourly
        (container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, rx_bytes, tx_bytes, net_seconds)
        VALUES (?1, ?2, 'earner', 12, 24.0, 12, 600.0, 12, 7, ?3, 3600)";
    let db = db(dir);
    db.busy_timeout(LONG).unwrap();
    db.execute(row, (container, hour, sent)).unwrap();
}

/// The folder of the notes about the engine `id`.
/// What is recorded about `slug` under the name `event`, the oldest first.
pub fn recorded(dir: &Path, slug: &str, event: &str) -> Vec<String> {
    let db = db(dir);
    let all = "SELECT detail FROM runtime_events WHERE slug = ?1 AND event = ?2 ORDER BY rowid";
    let mut all = db.prepare(all).unwrap();
    let rows = all.query_map([slug, event], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// What the user reads of a step that the end of the app stopped.
pub fn closing() -> String {
    cashpilot_desktop_app::i18n::say("go.runtime.lock.closing", &[])
}

pub fn notes(dir: &Path, kind: &str, id: &str) -> PathBuf {
    let anywhere = EndpointTarget::Unix {
        path: PathBuf::new(),
    };
    let engine = cashpilot_docker_engine::host::engine_folder(id, &anywhere);
    dir.join("data").join(kind).join(engine)
}

/// It is there at once with all its text, because an app can read it meanwhile.
pub fn write_note(dir: &Path, engine: &str, name: &str, note: Value) {
    let new = dir.join(format!("{name}.new"));
    std::fs::write(&new, note.to_string()).unwrap();
    let dir = notes(dir, "image_update_settling", engine);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::rename(new, dir.join(name)).unwrap();
}

/// A container that a deploy with the label `attempt` made.
pub fn made_by(attempt: &str) -> Value {
    json!({"Labels": {"cashpilot.attempt": attempt}})
}
