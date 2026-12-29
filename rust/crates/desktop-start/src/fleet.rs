//! The fleet: the server that this computer is joined to, the devices that report here, the LAN
//! miners, and the devices that a provider does not know yet.

mod register;

use crate::history::hand_over;
use crate::ip_checks::this_line;
use crate::native::Native;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    AppState, BoxFuture, ContainerInfo, ContainerRuntime, DesktopApp, Firewall, FirewallError,
    FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState, JoinRequest, JoinResult, Keychain,
    PairingEnroller, PairingError, SaveSettingsOutcome, UpstreamProvider, credentials_on,
    first_lan_address,
};
use cashpilot_desktop_earnings::{DeviceState, EarningsApp};
use cashpilot_desktop_firewall::{ServerCommandsFirewall, is_rule_to_go};
use cashpilot_desktop_fleet::db::{self, DbStep, FleetDb};
use cashpilot_desktop_fleet::miners::{
    MINER_READ_INTERVAL, MinerProbe, MinerReader, NetworkMinerProbe,
};
use cashpilot_desktop_fleet::mode::{self, DesktopPairingEnroller};
pub use cashpilot_desktop_fleet::mode::{LeaveResult, ModeState};
use cashpilot_desktop_fleet::{
    DEFAULT_CONFIG_SYNC_INTERVAL, DEVICE_LINK_TICK, DesktopAppDeployHost, DesktopUpstreamManager,
    DeviceLinkRegistrar, DeviceLinkRetry, DeviceLinkSpec, FailureExplanation, FleetCopies,
    FleetStateInputs, HeartbeatExtras, HttpUpstreamTransport, HttpWorkerCommandTransport, HubState,
    LeadServiceMeta, LiveReading, MODE_FOLLOWER, MODE_LEAD, MetricsBalance, MetricsInputs,
    PairingStore, UpstreamTransport, WorkerCommandTransport, gpu_grants, heartbeat_client_id,
    list_fleet_devices, removal_was_asked, render_metrics, retry_device_links_once, serve_hub,
    stored_containers, sweep_fleet, worker_targets,
};
pub use cashpilot_desktop_fleet::{
    FleetState, LiveDeviceLinkRegistrar, WorkerDeployRequest, WorkerDeployResult,
};
use cashpilot_desktop_native::secretenv::earner_secrets_report;
use cashpilot_desktop_runtime::config::{DesktopConfig, Pairing, load_config};
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_services::DesktopCatalogProvider;
use chrono::Utc;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tokio_util::sync::CancellationToken;

const NOT_STARTED: &str = "the app has not started yet";

/// What the fleet reaches outside of this app. A test gives others.
pub struct FleetParts {
    pub upstream: Arc<dyn UpstreamTransport>,
    pub workers: Arc<dyn WorkerCommandTransport>,
    pub miners: Arc<dyn MinerProbe>,
    pub links: LiveDeviceLinkRegistrar,
    /// Opens the port for the devices that report here, at the address of the settings.
    pub listen: fn(&str, u16) -> std::io::Result<TcpListener>,
    /// The release that a heartbeat names. Empty is not known.
    pub version: &'static str,
    /// How often a change that another process saved is looked for.
    pub sync: Duration,
}

impl FleetParts {
    pub fn product() -> Self {
        // Only TLS that is missing in this build can fail here, as in the other clients.
        let built = "an HTTP client can be made";
        Self {
            upstream: Arc::new(HttpUpstreamTransport::new()),
            workers: Arc::new(HttpWorkerCommandTransport::new().expect(built)),
            miners: Arc::new(NetworkMinerProbe::new().expect(built)),
            links: LiveDeviceLinkRegistrar::default(),
            listen: |address, port| {
                let address = address.trim().trim_start_matches('[').trim_end_matches(']');
                // Go takes an empty address for all of them.
                let all = if address.is_empty() {
                    "0.0.0.0"
                } else {
                    address
                };
                TcpListener::bind((all, port))
            },
            version: "",
            sync: DEFAULT_CONFIG_SYNC_INTERVAL,
        }
    }
}

/// The database of the app. A write counts as its work, so it closes only after that.
struct Store(Weak<DesktopApp>);

impl Store {
    fn app(&self) -> Result<Arc<DesktopApp>, String> {
        self.0
            .upgrade()
            .ok_or_else(|| "the app has ended".to_owned())
    }
}

impl FleetDb for Store {
    fn read_step(&self, step: DbStep<'_>) -> Result<(), String> {
        self.app()?.read_step(step)
    }

    fn write_step(&self, step: DbStep<'_>) -> Result<(), String> {
        let app = self.app()?;
        let _work = app.running().begin()?;
        app.write_step(step)
    }
}

/// What is known from the start of the app on.
struct Opened {
    dir: PathBuf,
    /// The name of this computer.
    name: String,
    link: Arc<DesktopUpstreamManager>,
}

/// It is part of the engines of the app, so it holds the app only weakly.
pub struct Fleet {
    app: Weak<DesktopApp>,
    db: Arc<Store>,
    keychain: Arc<dyn Keychain>,
    firewall: Arc<SavedRule>,
    catalog: Arc<DesktopCatalogProvider>,
    upstream: Arc<dyn UpstreamTransport>,
    workers: Arc<dyn WorkerCommandTransport>,
    miners: Arc<MinerReader>,
    links: LiveDeviceLinkRegistrar,
    listen: fn(&str, u16) -> std::io::Result<TcpListener>,
    version: &'static str,
    sync: Duration,
    /// Which devices the providers know, as the collection of the balances found it.
    devices: Arc<DeviceState>,
    copies: Arc<FleetCopies>,
    opened: OnceLock<Opened>,
    hub: OnceLock<Arc<HubState>>,
    earnings: Arc<OnceLock<Weak<EarningsApp>>>,
    /// It holds the app, so it is held only weakly here.
    native: OnceLock<Weak<Native>>,
}

/// What runs in Docker, and the programs that run without it ([`Native::beside`]). On an error the
/// heartbeat has the rows, and those have both.
fn with_programs(
    runtime: &Arc<dyn ContainerRuntime>,
    programs: Weak<Native>,
) -> LiveReading<ContainerInfo> {
    let docker = LiveReading::from_runtime(Arc::clone(runtime));
    LiveReading::from_async(move |cancel| {
        let (docker, programs) = (docker.clone(), programs.clone());
        Box::pin(async move {
            let read = docker.read(cancel.clone()).await;
            beside(&programs, &cancel, read)
        })
    })
}

/// A reading that a stop cut short says nothing about Docker.
fn beside(
    programs: &Weak<Native>,
    cancel: &CancellationToken,
    docker: Result<Vec<ContainerInfo>, String>,
) -> Result<Vec<ContainerInfo>, String> {
    match programs.upgrade() {
        Some(programs) if !cancel.is_cancelled() => programs.beside(docker),
        _ => docker,
    }
}

impl Fleet {
    pub(crate) fn new(
        app: &Weak<DesktopApp>,
        keychain: Arc<dyn Keychain>,
        firewall: Arc<dyn Firewall>,
        catalog: Arc<DesktopCatalogProvider>,
        devices: Arc<DeviceState>,
        parts: FleetParts,
    ) -> Self {
        let (unlinked, seen) = (Arc::clone(&devices), Arc::clone(&devices));
        let links = parts
            .links
            .with_unlinked_fn(Arc::new(move |slug| unlinked.unlinked(slug)))
            .with_state_update_fn(Arc::new(move |slug, id, login, linked| match linked {
                Some(linked) => {
                    seen.end_check(slug, id, login, linked);
                    if linked {
                        seen.set_added(slug, login, Some(id));
                    }
                }
                None => seen.note_device(slug, id),
            }));
        let (changed, failed) = (app.clone(), app.clone());
        let copies = FleetCopies::new()
            .with_announce(Arc::new(move || {
                if let Some(app) = changed.upgrade() {
                    app.emit_changed();
                }
            }))
            .with_emit_error(Arc::new(move |scope, error| {
                if let Some(app) = failed.upgrade() {
                    app.emit_error(scope, error);
                }
            }));
        Self {
            app: app.clone(),
            db: Arc::new(Store(app.clone())),
            keychain,
            firewall: Arc::new(SavedRule {
                inner: firewall,
                dir: OnceLock::new(),
            }),
            catalog,
            upstream: parts.upstream,
            workers: parts.workers,
            miners: Arc::new(MinerReader::new(parts.miners)),
            links,
            listen: parts.listen,
            version: parts.version,
            sync: parts.sync,
            devices,
            copies: Arc::new(copies),
            opened: OnceLock::new(),
            hub: OnceLock::new(),
            earnings: Arc::default(),
            native: OnceLock::new(),
        }
    }

    pub(crate) fn programs_of(&self, native: &Arc<Native>) {
        let _ = self.native.set(Arc::downgrade(native));
    }

    /// What Docker answered, and the programs beside it ([`Native::beside`]).
    pub(crate) fn with_programs(
        &self,
        cancel: &CancellationToken,
        docker: Result<Vec<ContainerInfo>, String>,
    ) -> Result<Vec<ContainerInfo>, String> {
        beside(self.native.get().unwrap_or(&Weak::new()), cancel, docker)
    }

    pub(crate) fn firewall(&self) -> Arc<dyn Firewall> {
        Arc::new(Unasked(Arc::clone(&self.firewall)))
    }

    fn app(&self) -> Result<Arc<DesktopApp>, String> {
        let app = self.db.app()?;
        app.ready()?;
        Ok(app)
    }

    fn opened(&self) -> Result<&Opened, String> {
        self.opened.get().ok_or_else(|| NOT_STARTED.to_owned())
    }

    /// Say where the app has its data and what this computer is called. Nothing is sent yet, but
    /// a save of the settings can join from now on.
    pub(crate) fn open(&self, dir: &Path, name: &str) {
        let _ = self.firewall.dir.set(dir.to_owned());
        self.opened.get_or_init(|| Opened {
            dir: dir.to_owned(),
            name: name.to_owned(),
            link: Arc::new(self.link(dir, name)),
        });
    }

    fn link(&self, dir: &Path, name: &str) -> DesktopUpstreamManager {
        let keychain = Arc::clone(&self.keychain);
        let link = DesktopUpstreamManager::new(dir, name, keychain, Arc::clone(&self.upstream));
        let Some(app) = self.app.upgrade() else {
            return link;
        };
        link.set_parent(app.cancellation_token());
        let fence = self.app.clone();
        link.with_running(app.running().clone())
            .with_exits_changed_fn(Arc::new(move || {
                if let Some(app) = fence.upgrade() {
                    app.due().fence.notify_one();
                }
            }))
            .with_extras_fn(self.extras())
            .with_history_fn(hand_over(dir.to_owned(), Arc::clone(&self.earnings)))
    }

    /// What a heartbeat says about this computer (Go `upstreamPayload`).
    ///
    /// It names no address for commands: this app takes none from a server yet.
    fn extras(&self) -> Arc<dyn Fn() -> HeartbeatExtras + Send + Sync> {
        let (app, db) = (self.app.clone(), Arc::clone(&self.db));
        let miners = Arc::clone(&self.miners);
        let programs = self.native.get().cloned().unwrap_or_default();
        let version = self.version.to_owned();
        let grants = gpu_grants(self.catalog.shared_catalog().services());
        Arc::new(move || {
            let Some(app) = app.upgrade() else {
                return HeartbeatExtras::default();
            };
            let engines = app.engines();
            let secrets = app.wants_secret_files().map(|chosen| {
                json!(earner_secrets_report(
                    chosen,
                    engines.runtime.start_programs()
                ))
            });
            HeartbeatExtras {
                stored_containers: db::read(db.as_ref(), stored_containers).unwrap_or_default(),
                live_containers: Some(with_programs(&engines.runtime, programs.clone())),
                // Nothing reads the copies behind a proxy yet, so they are not known.
                live_proxied: None,
                egress_ip: engines.lan_fence.known_egress_ip().unwrap_or_default(),
                version: version.clone(),
                gpu_grants: Some(grants.clone()),
                earner_secrets: secrets.ok(),
                miners: miners.snapshot(),
            }
        })
    }

    /// The public addresses of the user's other computers that the server knows, and whether
    /// that list is complete.
    pub(crate) fn server_exits(&self) -> (Vec<String>, bool) {
        let Some(on) = self.opened.get() else {
            return (Vec::new(), false);
        };
        let st = on.link.snapshot();
        (st.fleet_exits, st.fleet_exits_known)
    }

    /// The name of the server that gives the alerts for almost no traffic instead of this app, or
    /// nothing.
    pub(crate) fn stall_server(&self, now: i64) -> String {
        let on = self.opened.get();
        on.map_or_else(String::new, |on| on.link.stall_server(now))
    }

    /// The sweep of the devices that are silent, for the cycle of the collection.
    pub(crate) fn sweep(&self, offline: i64, mobile: i64, reap: i64) -> Result<(u64, u64), String> {
        sweep_fleet(self.db.as_ref(), &self.copies, offline, mobile, reap)
    }

    /// Tells the window to read the state again.
    pub(crate) fn announcer(&self) -> Arc<dyn Fn() + Send + Sync> {
        let app = self.app.clone();
        Arc::new(move || {
            if let Some(app) = app.upgrade() {
                app.emit_changed();
            }
        })
    }

    /// Open the port for the devices that report here (Go `startFleetAPI`). A port that is taken
    /// is told, and everything else goes on.
    pub(crate) fn listen(&self, earnings: &Arc<EarningsApp>) -> Option<TcpListener> {
        let _ = self.earnings.set(Arc::downgrade(earnings));
        let app = self.app().ok()?;
        let opened = || {
            let config = app.live_config()?;
            let key = app.fleet_key()?;
            let master = app.with_store_and_key(|_, key| *key.as_bytes())?;
            let (own, metrics) = (self.app.clone(), self.metrics(earnings));
            let hub = HubState::new(
                Arc::clone(&self.db) as _,
                master,
                config.fleet_server_enabled,
                config.metrics_enabled,
                Some(key),
            )
            .with_fleet_copies(Arc::clone(&self.copies))
            .with_metrics_body(metrics)
            .with_own_egress_fn(Arc::new(move || {
                let own = own.upgrade();
                let own = own.and_then(|app| app.engines().lan_fence.known_egress_ip());
                own.unwrap_or_default()
            }));
            let _ = self.hub.set(Arc::new(hub));
            let port = (self.listen)(&config.fleet_bind_address, config.fleet_port);
            let port = port.map_err(|e| {
                let (address, port) = (&config.fleet_bind_address, config.fleet_port);
                format!("listen tcp {address}:{port}: {e}")
            })?;
            port.set_nonblocking(true).map_err(|e| e.to_string())?;
            let at = port.local_addr().map_err(|e| e.to_string())?;
            let on = self.opened()?;
            on.link.set_fleet_listen_addr(Some(at.to_string()));
            Ok::<_, String>(port)
        };
        opened()
            .inspect_err(|e| app.emit_error("fleet-api", e))
            .ok()
    }

    /// Answer the devices on `port` until the app closes.
    pub(crate) async fn serve(self: Arc<Self>, port: Arc<TcpListener>) {
        let (Ok(app), Some(hub)) = (self.app(), self.hub.get()) else {
            return;
        };
        let port = port.try_clone().and_then(|port| {
            // On Windows the cloned listener can block a Tokio worker in accept.
            port.set_nonblocking(true)?;
            tokio::net::TcpListener::from_std(port)
        });
        match port {
            Ok(port) => serve_hub(port, Arc::clone(hub), app.cancellation_token()).await,
            Err(e) => app.emit_error("fleet-api", &e.to_string()),
        }
    }

    fn metrics(&self, earnings: &Arc<EarningsApp>) -> Arc<dyn Fn() -> String + Send + Sync> {
        let (db, earnings) = (Arc::clone(&self.db), Arc::downgrade(earnings));
        Arc::new(move || {
            let mut said = MetricsInputs::default();
            let now = Utc::now();
            if let Some(earnings) = earnings.upgrade() {
                let latest = earnings.latest_earnings().unwrap_or_default();
                let sum = earnings.compute_earnings_summary_at(&latest, now.timestamp_millis());
                (
                    said.earnings_total,
                    said.earnings_today,
                    said.earnings_month,
                ) = (sum.total, sum.today, sum.month);
                said.balances = latest
                    .into_iter()
                    .map(|row| MetricsBalance {
                        failed: !row.error.is_empty(),
                        platform: row.platform,
                        balance: row.balance,
                        currency: row.currency,
                    })
                    .collect();
                said.collect_interval_minutes = f64::from(collect_minutes(earnings.app()));
            }
            said.devices = db::read(db.as_ref(), list_fleet_devices).unwrap_or_default();
            render_metrics(&said, now)
        })
    }

    /// Retry the devices that a provider did not know yet, until the app closes.
    pub(crate) async fn keep_the_links(self: Arc<Self>) {
        let Ok(app) = self.app() else {
            return;
        };
        let cancel = app.cancellation_token();
        let pass = move |now, cancel| {
            let this = Arc::clone(&self);
            Box::pin(async move { this.retry_links(now, cancel).await }) as BoxFuture<'static, ()>
        };
        let retry = DeviceLinkRetry::start(&cancel, DEVICE_LINK_TICK, Arc::new(pass));
        until_it_ends(retry.into_task()).await;
    }

    /// One pass (Go `retryDeviceLinks`).
    pub async fn retry_links(&self, now: i64, cancel: CancellationToken) {
        let Ok(app) = self.app() else {
            return;
        };
        let Ok(_work) = app.running().begin() else {
            return;
        };
        let entries = app.engines().catalog.entries().into_iter();
        let specs = entries.filter_map(|entry| {
            let link = entry.device_link?;
            let spec = DeviceLinkSpec {
                slug: entry.slug.clone(),
                service_name: entry.name,
                id_env: link.id_env,
                url_template: link.url,
                steps: link.steps,
            };
            Some((entry.slug, spec))
        });
        let specs: BTreeMap<_, _> = specs.collect();
        let Ok(key) = app.with_store_and_key(|_, key| MasterKey::clone(key)) else {
            return;
        };
        let saved = move |conn: &Connection, slug: &str| credentials_on(conn, &key, slug).ok();
        let links: &dyn DeviceLinkRegistrar = &self.links;
        let done = retry_device_links_once(self.db.as_ref(), &specs, &saved, links, now, cancel);
        match done.await {
            Ok(added) if added.is_empty() => {}
            Ok(_) => app.emit_changed(),
            Err(e) => eprintln!("device links: {e}"),
        }
    }

    /// Read the LAN miners of the settings, until the app closes.
    pub(crate) async fn keep_the_miners(self: Arc<Self>) {
        let Ok(app) = self.app() else {
            return;
        };
        let list = self.app.clone();
        let list = move || {
            let config = list.upgrade().and_then(|app| app.live_config().ok());
            config.map(|c| c.miners).unwrap_or_default()
        };
        let cancel = app.cancellation_token();
        let task = self
            .miners
            .spawn(Arc::new(list), MINER_READ_INTERVAL, cancel);
        until_it_ends(task).await;
    }

    /// Report to the server while this computer is joined to one, and follow what another process
    /// saves, until the app closes (Go `startUpstream` and `startConfigSync`).
    pub(crate) async fn keep_the_link(self: Arc<Self>) {
        let (Ok(app), Ok(on)) = (self.app(), self.opened()) else {
            return;
        };
        let cancel = app.cancellation_token();
        on.link.start_upstream(None).await;
        let mut tick = interval_at(Instant::now() + self.sync, self.sync);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while cancel.run_until_cancelled(tick.tick()).await.is_some() {
            // Another process can keep the settings for a moment. The next look has them.
            let _ = app.reload_config_off_worker().await;
            self.follow_the_settings(false);
            on.link.sync_config_once(None).await;
        }
    }

    /// Take over what the settings say now. `joined`: a join was saved just now.
    ///
    /// The switch of the hub comes from the file, as the server does: another process can keep
    /// the settings for so long that a join is not in memory yet, and a member is no hub. A file
    /// that cannot be read says nothing about the switch, so it stays as it is. After a join it
    /// is off, because the join turned it off in the write that names the server.
    fn follow_the_settings(&self, joined: bool) {
        let saved = self.opened().and_then(|on| load_config(&on.dir));
        let on = match saved {
            Ok((config, true)) => Some(config.fleet_server_enabled),
            _ => joined.then_some(false),
        };
        if let (Some(hub), Some(on)) = (self.hub.get(), on) {
            hub.set_fleet_server_enabled(on);
        }
        if let Ok(config) = self.app().and_then(|app| app.live_config()) {
            self.miners.sync_list(&config.miners, Utc::now());
        }
    }

    /// The Fleet page (Go `GetFleetState`). It reads the store.
    pub fn get_fleet_state(&self) -> Result<FleetState, String> {
        let (app, on) = (self.app()?, self.opened()?);
        let config = app.live_config()?;
        let key = app.fleet_key()?;
        let services = self.catalog.list_visible().len();
        let (listen, lan) = (on.link.fleet_listen_addr(), first_lan_address());
        let mut state = app.with_store_and_key(|store, master| {
            cashpilot_desktop_fleet::get_fleet_state(&FleetStateInputs {
                conn: store.connection(),
                master_key: master.as_bytes(),
                hostname: &on.name,
                hostname_prefix: &config.hostname_prefix,
                fleet_bind_address: &config.fleet_bind_address,
                fleet_port: config.fleet_port,
                fleet_server_enabled: config.fleet_server_enabled,
                joined: joined(&config),
                listen_addr: listen.as_deref().unwrap_or_default(),
                lan_address: &lan,
                fleet_key: key.expose(),
                visible_services_count: services,
                local_miners: self.miners.snapshot(),
                now: Utc::now(),
            })
        })??;
        state.this_line = this_line(&app, &on.dir);
        Ok(state)
    }

    /// Go `AddFleetDevice`. It writes to the store.
    pub fn add_fleet_device(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<FleetState, String> {
        self.app()?;
        let (db, copies) = (self.db.as_ref(), &self.copies);
        cashpilot_desktop_fleet::add_fleet_device(db, copies, values, Utc::now())?;
        self.get_fleet_state()
    }

    /// Go `RemoveFleetDevice`. It writes to the store.
    pub fn remove_fleet_device(&self, id: i64) -> Result<FleetState, String> {
        self.app()?;
        cashpilot_desktop_fleet::remove_fleet_device(self.db.as_ref(), &self.copies, id)?;
        self.get_fleet_state()
    }

    /// Fill what the state of the window says about the fleet. It reads the store.
    pub fn fill(&self, state: &mut AppState) -> Result<(), String> {
        let (app, on) = (self.app()?, self.opened()?);
        let config = app.live_config()?;
        let window = |v| serde_json::to_value(v).map_err(|e: serde_json::Error| e.to_string());
        state.fleet = on.link.fleet_view().map(window).transpose()?;
        let health = on.link.snapshot().health;
        let status = mode::pairing_status(&config, &on.dir, self.keychain.as_ref(), &health);
        state.pairing = status
            .map(|s| serde_json::to_value(s).map_err(|e| e.to_string()))
            .transpose()?;
        let targets = app.with_store_and_key(|store, master| {
            let hub_on = config.fleet_server_enabled;
            let (conn, master) = (store.connection(), master.as_bytes());
            worker_targets(conn, master, joined(&config), hub_on, Utc::now())
        })??;
        state.worker_targets = targets
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        state.added_devices = self.devices.added(|slug| app.get_credentials(slug).ok());
        state.stalls_server = on.link.stall_server(Utc::now().timestamp());
        Ok(())
    }

    /// Go `GetModeState`.
    pub async fn get_mode_state(&self) -> Result<ModeState, String> {
        let (app, on) = (self.app()?, self.opened()?);
        let health = on.link.snapshot().health;
        let cancel = app.cancellation_token();
        let program = program();
        let read = app.with_store(|store| {
            mode::get_mode_state(
                &on.dir,
                store.connection(),
                self.keychain.as_ref(),
                self.firewall.as_ref(),
                &program,
                &on.name,
                &health,
                cancel,
            )
        })?;
        read.await
    }

    /// Go `recoverServerCommandsFirewall`: an earlier version can have left its rule, also without
    /// a note. Then it is noted that it must go, and Settings says so until it is gone. This only
    /// reads the firewall, so the user is asked nothing.
    pub(crate) async fn look_for_an_old_rule(&self) {
        let system = self.firewall.inner.as_ref();
        let (Ok(app), Ok(on)) = (self.app(), self.opened()) else {
            return;
        };
        if !system.rule_needed() {
            return;
        }
        let looked = async {
            let before = on.saved()?;
            let keys = PairingStore::new(&on.dir, self.keychain.as_ref());
            ServerCommandsFirewall::new(&on.dir, system, program())
                .with_publisher(&keys)
                .recover_at_start(before.mode == MODE_LEAD, app.cancellation_token())
                .await?;
            if on.saved()?.pairing_revision != before.pairing_revision {
                app.reload_config_off_worker().await?;
                // Settings can be open already.
                app.emit_changed();
            }
            Ok::<_, String>(())
        };
        if let Err(e) = looked.await {
            eprintln!("cannot look for the firewall rule of an earlier version: {e}");
        }
    }

    /// Go `RetryServerCommandsFirewallRemoval`. Windows asks the user before the rule goes.
    pub async fn retry_firewall_removal(&self) -> Result<(), String> {
        let (app, on) = (self.app()?, self.opened()?);
        let keys = PairingStore::new(&on.dir, self.keychain.as_ref());
        ServerCommandsFirewall::new(&on.dir, self.firewall.as_ref(), program())
            .with_publisher(&keys)
            .remove_rule_for_leave(joined(&on.saved()?), app.cancellation_token())
            .await
    }

    /// Go `StartAsLead`: "Run everything here" in the first run.
    pub async fn start_as_lead(&self) -> Result<(), String> {
        let (app, on) = (self.app()?, self.opened()?);
        let before = on.saved()?;
        let keys = self.keychain.as_ref();
        let (firewall, cancel) = (self.firewall.as_ref(), app.cancellation_token());
        mode::start_as_lead(&on.dir, keys, firewall, &program(), &on.name, cancel).await?;
        self.after_a_switch(&app, on, &before, "").await;
        Ok(())
    }

    /// Go `SwitchToLead`: leave the server.
    pub async fn switch_to_lead(&self) -> Result<LeaveResult, String> {
        let (app, on) = (self.app()?, self.opened()?);
        let before = on.saved()?;
        let keys = self.keychain.as_ref();
        let (firewall, cancel) = (self.firewall.as_ref(), app.cancellation_token());
        let left =
            mode::switch_to_lead(&on.dir, keys, firewall, &program(), &on.name, cancel).await?;
        self.after_a_switch(&app, on, &before, "").await;
        Ok(left)
    }

    /// Go `JoinCashPilot`.
    pub async fn join_cashpilot(&self, req: &JoinRequest) -> Result<JoinResult, String> {
        let (app, on) = (self.app()?, self.opened()?);
        let cancel = app.cancellation_token();
        let id = heartbeat_client_id(&on.dir, &on.name, &cancel).await;
        let before = on.saved()?;
        let join = app.with_store(|store| {
            mode::join_cashpilot(
                &on.dir,
                Some(store.connection()),
                self.keychain.as_ref(),
                self.upstream.as_ref(),
                req,
                &on.name,
                &id,
                self.version,
                cancel,
            )
        })?;
        let mut joined = join.await?;
        if joined.ok {
            let server = &joined.server_url;
            self.after_a_switch(&app, on, &before, server).await;
            // Nothing here takes commands yet, whatever the setting says for later.
            joined.server_commands_on = false;
        }
        Ok(joined)
    }

    /// Follow what a join to `server` or a leave (`""`) saved. It is saved already, so nothing
    /// here undoes it.
    async fn after_a_switch(
        &self,
        app: &DesktopApp,
        on: &Opened,
        before: &DesktopConfig,
        server: &str,
    ) {
        if let Err(e) = app.reload_config_off_worker().await {
            app.emit_error("settings", &e);
        }
        self.follow_the_settings(!server.is_empty());
        // From the file too. One that cannot be read does not undo the switch.
        let now = on.saved().map(|now| now.upstream_url);
        let now = now.unwrap_or_else(|_| server.to_owned());
        let server = now.trim();
        on.link.stop_upstream().await;
        on.link
            .record_pairing(server, FailureExplanation::default());
        on.link.start_upstream(None).await;
        if server.is_empty()
            && !before.upstream_url.trim().is_empty()
            && let Some(earnings) = self.earnings.get().and_then(Weak::upgrade)
        {
            // The server read the balances until now.
            let minutes = u64::from(collect_minutes(app));
            earnings.run_scheduler(Duration::from_secs(60 * minutes));
        }
        app.emit_changed();
    }

    /// The service as the commands to a worker need it.
    fn service(&self, slug: &str) -> Option<LeadServiceMeta> {
        let own = self.catalog.get(slug)?;
        if !own.custom {
            return Some(LeadServiceMeta::from_value(&own.raw));
        }
        // One of the user. The deploy says that those run only here.
        let own = json!({"slug": own.slug, "name": own.name});
        Some(LeadServiceMeta::from_value(&own))
    }

    /// Go `DeployToWorker`.
    pub async fn deploy_to_worker(
        &self,
        slug: &str,
        req: &WorkerDeployRequest,
    ) -> Result<WorkerDeployResult, String> {
        let (app, on) = (self.app()?, self.opened()?);
        let unknown = || say("go.app.unknownService", &[("slug", slug)]);
        let service = self.service(slug).ok_or_else(unknown)?;
        let (config, master) = self.as_lead(&app)?;
        let host = DesktopAppDeployHost {
            app: &app,
            app_dir: on.dir.clone(),
        };
        cashpilot_desktop_fleet::deploy_to_worker(
            self.db.as_ref(),
            &self.copies,
            &master,
            joined(&config),
            config.fleet_server_enabled,
            &service,
            req,
            &host,
            self.workers.as_ref(),
            Utc::now(),
            app.cancellation_token(),
        )
        .await
    }

    /// Go `CommandWorkerCopy`. `named` are the copies that the question of a removal named.
    pub async fn command_worker_copy(
        &self,
        worker: i64,
        slug: &str,
        command: &str,
        instance: i32,
        named: &[i32],
    ) -> Result<String, String> {
        let app = self.app()?;
        let service = self.service(slug);
        let (config, master) = self.as_lead(&app)?;
        if command == "remove" && instance <= 1 {
            removal_was_asked(self.db.as_ref(), worker, slug, named)?;
        }
        cashpilot_desktop_fleet::command_worker_copy(
            self.db.as_ref(),
            &self.copies,
            &master,
            joined(&config),
            config.fleet_server_enabled,
            worker,
            slug,
            command,
            instance,
            service.as_ref(),
            self.workers.as_ref(),
            Utc::now(),
            app.cancellation_token(),
        )
        .await
    }

    fn as_lead(&self, app: &DesktopApp) -> Result<(DesktopConfig, [u8; 32]), String> {
        let master = app.with_store_and_key(|_, key| *key.as_bytes())?;
        Ok((app.live_config()?, master))
    }
}

impl Opened {
    fn saved(&self) -> Result<DesktopConfig, String> {
        load_config(&self.dir).map(|(config, _)| config)
    }
}

fn joined(config: &DesktopConfig) -> bool {
    config.mode == MODE_FOLLOWER
}

/// How many minutes lie between two collections. From memory: another process can keep the
/// settings.
fn collect_minutes(app: &DesktopApp) -> u32 {
    let minutes = app.live_config().map(|c| c.collect_interval_minutes);
    match u32::try_from(minutes.unwrap_or_default()) {
        Ok(minutes) if minutes > 0 => minutes,
        _ => cashpilot_desktop_earnings::collect::DEFAULT_COLLECT_MINUTES as u32,
    }
}

/// This program, as the rule of the firewall names it.
fn program() -> String {
    let program = std::env::current_exe();
    program.map_or_else(|_| String::new(), |p| p.display().to_string())
}

/// A fault in the task goes on here, where the loop is started again.
async fn until_it_ends(task: JoinHandle<()>) {
    if let Err(fault) = task.await
        && fault.is_panic()
    {
        std::panic::resume_unwind(fault.into_panic());
    }
}

impl PairingEnroller for Fleet {
    fn enrol<'a>(
        &'a self,
        req: &'a JoinRequest,
        current: Option<&'a Pairing>,
        worker: Option<&'a str>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinResult, PairingError>> {
        Box::pin(async move {
            let on = self.opened().map_err(PairingError::Failed)?;
            let id = heartbeat_client_id(&on.dir, &on.name, &cancel).await;
            let (keychain, server) = (Arc::clone(&self.keychain), Arc::clone(&self.upstream));
            DesktopPairingEnroller::new(&on.dir, keychain, server, &on.name, id)
                .with_version(self.version)
                .enrol(req, current, worker, cancel)
                .await
        })
    }
}

impl UpstreamProvider for Fleet {
    fn fleet_listen_addr(&self) -> Option<String> {
        self.opened.get()?.link.fleet_listen_addr()
    }

    fn on_settings_saved<'a>(
        &'a self,
        outcome: &'a SaveSettingsOutcome,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.follow_the_settings(false);
            match self.opened.get() {
                Some(on) => on.link.on_settings_saved(outcome, cancel).await,
                None => Ok(()),
            }
        })
    }
}

/// The firewall of this computer. This app opens no port for a server, so it needs a rule only
/// where an earlier version noted that it made one, or that one still has to go. After a leave
/// one can be there without a note, so Settings looks, as in 2.3.0.
struct SavedRule {
    inner: Arc<dyn Firewall>,
    dir: OnceLock<PathBuf>,
}

impl SavedRule {
    fn noted(&self) -> bool {
        let Some(dir) = self.dir.get() else {
            return false;
        };
        let note = match std::fs::read(dir.join("pairing.json")) {
            Ok(note) => note,
            Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
        };
        // One that cannot be read can name a rule.
        serde_json::from_slice::<Pairing>(&note).map_or(true, |p| {
            p.remove_firewall || !p.firewall_program.is_empty() || p.server_url.is_empty()
        })
    }
}

impl Firewall for SavedRule {
    fn stand_in(&self) -> bool {
        self.inner.stand_in()
    }

    fn rule_needed(&self) -> bool {
        self.inner.rule_needed() && self.noted()
    }

    fn read_rule<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        self.inner.read_rule(id, cancel)
    }

    fn ensure_rule<'a>(
        &'a self,
        spec: &'a FirewallRuleSpec,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        self.inner.ensure_rule(spec, guard, cancel)
    }

    fn remove_rule<'a>(
        &'a self,
        id: &'a str,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        self.inner.remove_rule(id, guard, cancel)
    }
}

/// [`SavedRule`] for what the app does by itself, also at each start. Windows would ask the user
/// for a removal, so this one only looks whether the rule is gone. Settings has the button.
struct Unasked(Arc<SavedRule>);

impl Firewall for Unasked {
    fn stand_in(&self) -> bool {
        self.0.stand_in()
    }

    fn rule_needed(&self) -> bool {
        self.0.rule_needed()
    }

    fn read_rule<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        self.0.read_rule(id, cancel)
    }

    fn ensure_rule<'a>(
        &'a self,
        spec: &'a FirewallRuleSpec,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        self.0.ensure_rule(spec, guard, cancel)
    }

    fn remove_rule<'a>(
        &'a self,
        id: &'a str,
        _: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async move {
            let rule = self.0.read_rule(id, cancel).await?;
            match is_rule_to_go(&rule, &program()) {
                false => Ok(()),
                true => Err(FirewallError::ElevationRequired(say(
                    "go.app.firewall.cleanupPending",
                    &[],
                ))),
            }
        })
    }
}
