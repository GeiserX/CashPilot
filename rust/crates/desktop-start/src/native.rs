//! The services that run on this computer as a program, without Docker. This is the one place that
//! starts, stops, restarts, deploys and removes them, and that looks after those that run.
//!
//! Whoever has the turn of the data folder does it: the window, or the background helper once the
//! window is closed. A program outlives both. Each step has the lock of its service, the same one
//! that a change in Docker takes, so a service never runs in both places.

mod download;
mod host;

pub use download::Download;
pub use host::ThisFirewall;

use crate::Desktop;
use crate::docker::LiveDocker;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    ContainerError, ContainerInfo, ContainerRuntime, DeploymentRecord, DesktopApp, DirectStart,
    RemovalPlan, RemovalResult, Work,
};
use cashpilot_desktop_earnings::fields::field_secrets;
use cashpilot_desktop_native::firewall::{
    AdminStep, HostFirewall, NativeFirewall, name_admin_approval,
};
use cashpilot_desktop_native::native::{
    Downloader, Gate, NATIVE_RUNTIME_KIND, NativeDeploySpec, NativeError, NativeInfo,
    NativeProvider, NativeService, go_os_arch, stop_timeout_seconds,
};
use cashpilot_desktop_runtime::crypto::load_native_registry;
use cashpilot_desktop_runtime::fault::reached;
use cashpilot_desktop_runtime::handover::native_node::{
    has_the_usual_folder, is_of_this_version, may_start,
};
use cashpilot_desktop_runtime::handover::texts::folder_not_checked;
use cashpilot_desktop_runtime::native_registry::{self, LIST_WAIT, RegistryError};
use cashpilot_desktop_runtime::service_lock::ServiceLock;
use cashpilot_desktop_services::lifecycle::{
    RemovalRequest, delete_deployment_record, get_deployment, list_deployments,
    record_runtime_event, update_deployment_status, upsert_deployment,
};
use cashpilot_desktop_services::{DesktopCatalogProvider, ServiceRecord};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const RUNNING: &str = "running";
const STOPPED: &str = "stopped";
/// The pause before a stop that could not be saved is saved again.
const SAVE_AGAIN: Duration = Duration::from_millis(100);
/// The word of a refresh for a service whose row has nothing behind it any more.
const MISSING: &str = "missing";
/// Whether a service or a copy behind a proxy was put into Docker here.
const DOCKER_HAS_SOME: &str = "SELECT EXISTS (SELECT 1 FROM deployments WHERE runtime <> 'native')
    OR EXISTS (SELECT 1 FROM proxied_copies)";
const PROGRAMS_KNOWN: &str = "SELECT EXISTS (SELECT 1 FROM deployments WHERE runtime = 'native')";
/// After this time a person who waits for another change reads that.
const SAY_WAITING: Duration = Duration::from_secs(1);
/// How long a change of the list waits for its next try.
const LIST_AGAIN: Duration = Duration::from_millis(50);

/// What a test gives itself.
pub struct NativeParts {
    /// The system and the processor, in the words of the catalog.
    pub platform: (String, String),
    pub firewall: Arc<dyn NativeFirewall>,
    pub downloader: Arc<dyn Downloader>,
    /// The program that starts the others: this one, by a flag that `main` handles first. So the
    /// list has a program before it runs.
    pub gate: Gate,
}

impl NativeParts {
    pub fn product() -> Self {
        let (os, arch) = go_os_arch();
        Self {
            platform: (os.to_owned(), arch.to_owned()),
            firewall: Arc::new(HostFirewall(ThisFirewall)),
            downloader: Arc::new(Download::product()),
            gate: Gate::of_this_app(),
        }
    }
}

/// The user asks for this service to run.
pub(crate) struct Wanted<'a> {
    pub service: &'a ServiceRecord,
    /// The logins. The program gets those that the catalog declares for it.
    pub env: BTreeMap<String, String>,
    /// The change of the firewall that the user said yes to.
    pub approval: Option<AdminStep>,
    pub asked: &'a Asked,
}

type AllAsked = Arc<Mutex<BTreeMap<u64, Pending>>>;

/// A deploy that goes on and can run a program.
#[derive(Clone)]
struct Pending {
    slug: String,
    /// The image that the user chose for it.
    image: Option<String>,
    cancel: CancellationToken,
    by_user: Arc<AtomicBool>,
}

/// A deploy, from when the user asked for it to its end. A stop or a removal by the user ends it,
/// and so does the end of the app.
pub(crate) struct Asked {
    /// Also cancelled when the app closes.
    pub cancel: CancellationToken,
    app: CancellationToken,
    /// The user stopped or removed the service. That counts also when the app closes after it.
    by_user: Arc<AtomicBool>,
    /// Its place among all, when it can run a program.
    id: Option<u64>,
    all: AllAsked,
}

impl Asked {
    /// Why it goes on no more, for the user. It is no fault.
    pub fn ended(&self) -> Option<String> {
        let why = match self.app.is_cancelled() {
            true => "go.runtime.lock.closing",
            false => "go.runtime.start.stopped",
        };
        self.cancel.is_cancelled().then(|| say(why, &[]))
    }

    fn is_ended_by_the_user(&self) -> bool {
        self.by_user.load(Ordering::SeqCst)
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            lock(&self.all).remove(&id);
        }
    }
}

fn lock(all: &AllAsked) -> MutexGuard<'_, BTreeMap<u64, Pending>> {
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a service is that the user changes.
pub(crate) enum Place {
    /// Here, without Docker. It is held.
    Here(Alone),
    /// Nowhere: its first deploy as a program was going on, and that is over. It is held.
    Nowhere(Alone),
    Docker,
}

pub(crate) enum Target {
    Program,
    Offline,
    Docker,
    Restored(AdminStep),
}

pub struct Native {
    app: Arc<DesktopApp>,
    docker: LiveDocker,
    catalog: Arc<DesktopCatalogProvider>,
    platform: (String, String),
    firewall: Arc<dyn NativeFirewall>,
    downloader: Arc<dyn Downloader>,
    gate: Gate,
    provider: OnceLock<Arc<NativeProvider>>,
    asked: AllAsked,
    /// Whether Docker had something at its last answer.
    docker_had_some: AtomicBool,
    /// Why the last round failed, by service and event: see [`Native::failed`].
    noted: Mutex<BTreeMap<(String, &'static str), String>>,
}

/// The service is held, and a shutdown waits for the step.
pub(crate) struct Alone {
    lock: Arc<ServiceLock>,
    _work: Work,
}

impl Native {
    pub(crate) fn new(
        app: Arc<DesktopApp>,
        docker: LiveDocker,
        catalog: Arc<DesktopCatalogProvider>,
        parts: NativeParts,
    ) -> Self {
        Self {
            app,
            docker,
            catalog,
            platform: parts.platform,
            firewall: parts.firewall,
            downloader: parts.downloader,
            gate: parts.gate,
            provider: OnceLock::new(),
            asked: Arc::default(),
            docker_had_some: AtomicBool::new(false),
            noted: Mutex::default(),
        }
    }

    /// Say where the data folder is. Nothing is read or started yet.
    pub(crate) fn open(&self, app_dir: &Path) {
        self.provider.get_or_init(|| {
            let mut provider = NativeProvider::new(
                app_dir,
                Arc::new(self.docker.clone()),
                Arc::clone(&self.firewall),
                Arc::clone(&self.downloader),
            );
            provider.set_platform(&self.platform.0, &self.platform.1);
            provider.set_gate(self.gate.clone());
            let dir = app_dir.to_owned();
            // An earlier version can come back, so the answer is never kept. It knows nothing of
            // the turn of this process, and can work beside it.
            // When the list cannot be read now, the first time that it can counts. A program that
            // the earlier version started since then is not one that was there.
            let opened = chrono::Utc::now();
            let at_start = Mutex::new(left_by_an_earlier_version(&dir).ok());
            provider.set_may_start(move || {
                may_start(&dir)?;
                let now = left_by_an_earlier_version(&dir)?;
                let mut at_start = at_start.lock().unwrap();
                let at_start = at_start.get_or_insert_with(|| {
                    let was_there = |(_, start): &&(i32, String)| is_before(start, opened);
                    now.iter().filter(was_there).cloned().collect()
                });
                match now.is_subset(at_start) {
                    true => Ok(()),
                    false => Err(folder_not_checked()),
                }
            });
            let catalog = Arc::clone(&self.catalog);
            provider.set_catalog(move |slug| {
                let service = catalog.get(slug).filter(|s| !s.custom)?;
                Some(NativeService::from_catalog(&service.raw))
            });
            let app = Arc::downgrade(&self.app);
            provider.set_event_recorder(move |slug, event, detail| {
                if let Some(app) = app.upgrade() {
                    record_runtime_event(&app, slug, event, detail);
                }
            });
            Arc::new(provider)
        });
    }

    fn provider(&self) -> Result<&Arc<NativeProvider>, String> {
        self.app.ready()?;
        let provider = self.provider.get();
        provider.ok_or_else(|| say("go.runtime.lock.starting", &[]))
    }

    /// The names of the services of `catalog` that have a program for this computer.
    pub(crate) fn names_in(catalog: &DesktopCatalogProvider, parts: &NativeParts) -> Vec<String> {
        let all = catalog.list_visible();
        let here = all.iter().filter(|s| has_program(s, &parts.platform));
        here.map(|s| s.name.clone()).collect()
    }

    /// Whether `slug` is one that runs without Docker here, also while it is stopped. The row
    /// decides. Without one it is the list of the programs, which the row is made from again.
    pub fn runs_here(&self, slug: &str) -> Result<bool, String> {
        if let Some(row) = get_deployment(&self.app, slug)? {
            return Ok(row.runtime == NATIVE_RUNTIME_KIND);
        }
        let list = self.provider()?.read_registry();
        Ok(list.map_err(|e| e.to_string())?.entries.contains_key(slug))
    }

    /// The services that run without Docker here, also the stopped ones.
    pub fn names(&self) -> Result<BTreeSet<String>, String> {
        let list = self.provider()?.read_registry();
        let list = list.map_err(|e| e.to_string())?;
        let rows = list_deployments(&self.app)?;
        let on_docker = |slug: &String| {
            let row = rows.iter().find(|r| r.slug == *slug);
            row.is_some_and(|r| r.runtime != NATIVE_RUNTIME_KIND)
        };
        let mut all: BTreeSet<String> = list.entries.into_keys().collect();
        all.retain(|slug| !on_docker(slug));
        let native = rows.iter().filter(|r| r.runtime == NATIVE_RUNTIME_KIND);
        all.extend(native.map(|r| r.slug.clone()));
        Ok(all)
    }

    /// Whether a deploy of `service` runs it without Docker. What is on this computer stays where
    /// it is: on the other side it would be a second one, with a new identity.
    ///
    /// A new one runs without Docker when there is a program for this computer, except with an
    /// image that the user chose, and with a proxy.
    pub(crate) async fn takes(
        &self,
        service: &ServiceRecord,
        image: Option<&str>,
    ) -> Result<bool, String> {
        Ok(matches!(
            self.target(service, image).await?,
            Target::Program | Target::Offline
        ))
    }

    pub(crate) async fn target(
        &self,
        service: &ServiceRecord,
        image: Option<&str>,
    ) -> Result<Target, String> {
        use cashpilot_docker_engine::api::{self, mystnodes};
        let slug = &service.slug;
        if self.runs_here(slug)? {
            return Ok(Target::Program);
        }
        if !has_program(service, &self.platform) || get_deployment(&self.app, slug)?.is_some() {
            return Ok(Target::Docker);
        }
        let critical = service.raw["docker"]["critical_volumes"]
            .as_array()
            .is_some_and(|volumes| volumes.iter().any(|v| v["target"] == mystnodes::TARGET));
        if slug == "mysterium" && critical {
            let cancel = self.app.cancellation_token();
            let Some(session) = mystnodes::connect(&self.docker.engine, &cancel)
                .await
                .map_err(|e| e.to_string())?
            else {
                if image.is_some_and(|i| !i.trim().is_empty())
                    || self.app.routed_services()?.contains(slug)
                {
                    return Err(say("go.runtime.mystnodes.unreadable", &[]));
                }
                let status = self.app.runtime_status().await;
                if status.reason == cashpilot_desktop_app::engine_state::REASON_NOT_INSTALLED {
                    return Ok(Target::Program);
                }
                if status.seen.is_some_and(|s| s.ping_ok) || cancel.is_cancelled() {
                    return Err(say("go.runtime.mystnodes.unreadable", &[]));
                }
                return Ok(Target::Offline);
            };
            let checked = api::cancellable(
                &cancel,
                mystnodes::inspect(&session, &service.docker.image, None),
            )
            .await;
            session.close().await;
            if let Some(volume_id) = checked.map_err(|e| e.to_string())? {
                return Ok(Target::Restored(AdminStep {
                    needed: true,
                    kind: "mystnodes-volume".into(),
                    volume_id,
                    ..AdminStep::default()
                }));
            }
        }
        if image.is_some_and(|i| !i.trim().is_empty())
            || self.app.routed_services()?.contains(slug)
            || self.docker_has(slug).await?
        {
            return Ok(Target::Docker);
        }
        Ok(Target::Program)
    }

    /// Whether Docker has a container of `slug` that no row names yet. A Docker that does not run
    /// has none that could be seen. One that runs and does not answer that may have one.
    async fn docker_has(&self, slug: &str) -> Result<bool, String> {
        let cancel = self.app.cancellation_token();
        let engine = &self.docker.engine;
        if !engine.status(cancel.clone()).await.available {
            return Ok(false);
        }
        match engine.inspect(slug, 1, cancel).await {
            Ok(_) => Ok(true),
            Err(ContainerError::NotFound(_)) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The user asks for a deploy of `service`, with `image` when it is one of their choice.
    pub(crate) fn asked(&self, service: &ServiceRecord, image: Option<String>) -> Asked {
        let app = self.app.cancellation_token();
        let cancel = app.child_token();
        let by_user = Arc::new(AtomicBool::new(false));
        let id = has_program(service, &self.platform).then(|| {
            let mut all = lock(&self.asked);
            let id = all.last_key_value().map_or(0, |(id, _)| id + 1);
            let pending = Pending {
                slug: service.slug.clone(),
                image,
                cancel: cancel.clone(),
                by_user: Arc::clone(&by_user),
            };
            all.insert(id, pending);
            id
        });
        let all = Arc::clone(&self.asked);
        Asked {
            cancel,
            app,
            by_user,
            id,
            all,
        }
    }

    /// The deploys of `slug` that go on and can run a program.
    fn deploys_of(&self, slug: &str) -> Vec<Pending> {
        let all = lock(&self.asked);
        all.values().filter(|d| d.slug == slug).cloned().collect()
    }

    /// Where `slug` is, for a stop or a removal by the user. That ends each deploy of it until
    /// the new program is told to run, and a deploy that goes on saves the stop in any case.
    pub(crate) async fn place_to_end(&self, slug: &str) -> Result<Place, String> {
        let deploys = self.deploys_of(slug);
        for deploy in &deploys {
            deploy.by_user.store(true, Ordering::SeqCst);
            deploy.cancel.cancel();
        }
        self.place(slug, &deploys).await
    }

    /// `slug`, held for a change by the user, when it is here.
    pub(crate) async fn held_here(&self, slug: &str) -> Result<Option<Alone>, String> {
        match self.place(slug, &self.deploys_of(slug)).await? {
            Place::Here(alone) => Ok(Some(alone)),
            _ => Ok(None),
        }
    }

    /// While a deploy goes on, only its end says where the service is. So that is read under the
    /// lock of the service.
    async fn place(&self, slug: &str, deploys: &[Pending]) -> Result<Place, String> {
        if deploys.is_empty() && !self.runs_here(slug)? {
            return Ok(Place::Docker);
        }
        let alone = self.alone(slug).await?;
        if self.runs_here(slug)? {
            return Ok(Place::Here(alone));
        }
        match self.would_be_here(slug, deploys).await? {
            true => Ok(Place::Nowhere(alone)),
            false => Ok(Place::Docker),
        }
    }

    /// Whether one of `deploys` runs `slug` as a program.
    async fn would_be_here(&self, slug: &str, deploys: &[Pending]) -> Result<bool, String> {
        let Some(service) = self.catalog.get(slug) else {
            return self.runs_here(slug);
        };
        for deploy in deploys {
            if self.takes(&service, deploy.image.as_deref()).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a removal of `slug` is one of a program, also while its first deploy goes on.
    pub(crate) async fn is_removed_here(&self, slug: &str) -> Result<bool, String> {
        let deploys = self.deploys_of(slug);
        match deploys.is_empty() {
            true => self.runs_here(slug),
            false => self.would_be_here(slug, &deploys).await,
        }
    }

    fn name_of(&self, slug: &str) -> String {
        let service = self.catalog.get(slug);
        service.map_or_else(|| slug.to_owned(), |s| s.name)
    }

    fn stop_secs(&self, slug: &str) -> i64 {
        let service = self.catalog.get(slug);
        service.map_or(0, |s| {
            stop_timeout_seconds(&NativeService::from_catalog(&s.raw))
        })
    }

    /// Take `slug` for a change that a person asked for. Who waits for another change reads that.
    async fn alone(&self, slug: &str) -> Result<Alone, String> {
        let provider = self.provider()?;
        reached("waits for", Path::new(slug)).map_err(|e| e.to_string())?;
        // First, so that the user reads that the app closes, and not that the service is busy.
        let work = self.app.running().begin()?;
        let name = self.name_of(slug);
        let lock = provider.lock_for_change(slug, &name, self.stop_secs(slug));
        let lock = async {
            tokio::pin!(lock);
            if let Ok(lock) = tokio::time::timeout(SAY_WAITING, &mut lock).await {
                return lock;
            }
            let waiting = say("go.runtime.lock.waiting", &[("name", &name)]);
            self.app.emit_notice("containers", &waiting);
            lock.await
        };
        let cancel = self.app.cancellation_token();
        let lock = cancel.run_until_cancelled(lock).await;
        let lock = lock.ok_or_else(|| say("go.runtime.lock.closing", &[]))?;
        Ok(Alone {
            lock: lock.map_err(|e| e.to_string())?,
            _work: work,
        })
    }

    /// The variables that the catalog declares for the program of `slug`.
    fn declared(&self, slug: &str) -> BTreeSet<String> {
        let service = self.catalog.get(slug);
        let of = service.map(|s| NativeService::from_catalog(&s.raw));
        let env = of.map(|s| s.env).unwrap_or_default();
        env.into_iter().map(|(key, _)| key).collect()
    }

    /// The names of the logins of `slug` that its program does not get: those for its earnings, and
    /// the secret ones of its container. `None`: the catalog does not know the service.
    fn logins(&self, slug: &str) -> Option<BTreeSet<String>> {
        let service = self.catalog.get(slug)?;
        let secret = service.docker.env.iter().filter(|f| f.secret);
        let mut names: BTreeSet<String> = secret.map(|f| f.key.clone()).collect();
        names.extend(
            field_secrets(slug)
                .into_iter()
                .map(|(key, _)| key.to_owned()),
        );
        let declared = self.declared(slug);
        names.retain(|name| !declared.contains(name));
        Some(names)
    }

    /// Take the logins out of the entry of the held service that its program does not get. An
    /// earlier version wrote all saved logins there, as plain text, and a start again gives the
    /// program what the entry has. The process that runs is not touched, and what else is there
    /// stays: the user can have set it. `Err`: nothing may start by this entry now.
    ///
    /// Not before the takeover ended: that one sees in the entry which data folder the program has.
    async fn forget_logins(&self, held: &ServiceLock) -> Result<(), String> {
        may_start(held.app_dir())?;
        let list = native_registry::read(held.app_dir()).map_err(|e| e.to_string())?;
        let Some(entry) = list.entries.get(held.slug()) else {
            return Ok(());
        };
        has_the_usual_folder(entry)?;
        if entry.env.is_empty() {
            return Ok(());
        }
        let logins = self.logins(held.slug());
        let logins =
            logins.ok_or_else(|| say("go.services.unknownService", &[("slug", held.slug())]))?;
        let keep = |var: &String| {
            let key = var.split_once('=').map_or(var.as_str(), |(key, _)| key);
            !logins.contains(key)
        };
        if entry.env.iter().all(keep) {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + LIST_WAIT;
        loop {
            let done = native_registry::update_entry(held, |entry| {
                if let Some(entry) = entry {
                    entry.env.retain(keep);
                }
            });
            match done {
                Err(RegistryError::Lock(_) | RegistryError::Unwritten { .. })
                    if tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(LIST_AGAIN).await;
                }
                done => return done.map_err(|e| e.to_string()),
            }
        }
    }

    /// Do `step` of `slug`, and note how it ended: `done`, or `failed` with the reason.
    async fn change<F>(
        &self,
        alone: Alone,
        slug: &str,
        (done, failed): (&str, &str),
        step: impl FnOnce(Arc<NativeProvider>, Arc<ServiceLock>, i64) -> F,
    ) -> Result<(), String>
    where
        F: Future<Output = Result<(), NativeError>>,
    {
        let provider = Arc::clone(self.provider()?);
        let step = step(provider, Arc::clone(&alone.lock), self.stop_secs(slug)).await;
        if let Err(e) = step {
            let e = self.text_of(slug, e);
            record_runtime_event(&self.app, slug, failed, &e);
            // A stop or a restart that failed can have ended the program all the same.
            let _ = self.write_row(slug);
            return Err(e);
        }
        // It has another process now, or none.
        self.write_row(slug)?;
        record_runtime_event(&self.app, slug, done, "");
        Ok(())
    }

    fn text_of(&self, slug: &str, e: NativeError) -> String {
        match e {
            NativeError::Firewall(e) => name_admin_approval(e, &self.name_of(slug)).to_string(),
            e => e.to_string(),
        }
    }

    pub(crate) async fn start(&self, alone: Alone, slug: &str) -> Result<(), String> {
        let events = ("started", "start_error");
        self.change(alone, slug, events, |p, held, _| async move {
            let clean = self.forget_logins(&held).await;
            clean.map_err(NativeError::Text)?;
            p.start(&held, slug).await
        })
        .await
    }

    pub(crate) async fn stop(&self, alone: Alone, slug: &str) -> Result<(), String> {
        let events = ("stopped", "stop_error");
        self.change(alone, slug, events, |p, held, secs| async move {
            let done = p.stop(&held, slug, secs).await;
            // A stop never waits for this, and never fails because of it.
            let _ = self.forget_logins(&held).await;
            done
        })
        .await
    }

    pub(crate) async fn restart(&self, alone: Alone, slug: &str) -> Result<(), String> {
        let events = ("restarted", "restart_error");
        self.change(alone, slug, events, |p, held, secs| async move {
            let clean = self.forget_logins(&held).await;
            clean.map_err(NativeError::Text)?;
            p.restart(&held, slug, secs).await
        })
        .await
    }

    /// Stop `slug` and delete its program, its log, its rule of the firewall and its row.
    pub(crate) async fn remove(&self, alone: Alone, slug: &str) -> Result<(), String> {
        let removed = self.provider()?;
        let removed = removed.remove(&alone.lock, slug, self.stop_secs(slug));
        if let Err(e) = removed.await {
            let e = self.text_of(slug, e);
            record_runtime_event(&self.app, slug, "remove_error", &e);
            let _ = self.write_row(slug);
            return Err(e);
        }
        delete_deployment_record(&self.app, slug)?;
        record_runtime_event(&self.app, slug, "removed", "");
        Ok(())
    }

    /// A program has no data that the user could lose here, so there is nothing to ask about.
    pub(crate) fn plan_removal(&self, slug: &str) -> RemovalPlan {
        RemovalPlan {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            catalog_known: self.catalog.get(slug).is_some(),
            ..RemovalPlan::default()
        }
    }

    /// The change of the firewall that a deploy of `service` needs a yes for.
    pub(crate) fn admin_step(&self, service: &ServiceRecord) -> Result<AdminStep, String> {
        let of = NativeService::from_catalog(&service.raw);
        let step = self.provider()?.admin_step(&of, &service.slug);
        step.map_err(|e| self.text_of(&service.slug, e))
    }

    /// Keep any Windows rule in the same question as the new identity.
    pub(crate) fn offline_step(firewall: &AdminStep) -> AdminStep {
        AdminStep {
            needed: true,
            kind: "mystnodes-offline".into(),
            ..firewall.clone()
        }
    }

    /// Download the program of the service if it is not there yet, and run it.
    pub(crate) async fn deploy(&self, wanted: Wanted<'_>) -> Result<DeploymentRecord, String> {
        let slug = &wanted.service.slug;
        let alone = self.alone(slug).await?;
        // Docker and the exact firewall change may have changed while we waited.
        let approval = match self.target(wanted.service, None).await? {
            Target::Offline => {
                let firewall = self.admin_step(wanted.service)?;
                if !Self::offline_step(&firewall).approved_by(wanted.approval.as_ref()) {
                    return Err(say("go.runtime.mystnodes.unreadable", &[]));
                }
                firewall.needed.then_some(firewall)
            }
            Target::Program
                if wanted
                    .approval
                    .as_ref()
                    .is_none_or(|s| s.kind != "mystnodes-offline") =>
            {
                wanted.approval
            }
            _ => {
                let name = [("name", wanted.service.name.as_str())];
                return Err(say("go.runtime.native.changeRunning", &name));
            }
        };
        if let Some(why) = wanted.asked.ended() {
            return Err(why);
        }
        // When the new program cannot take its place, the one from before starts again.
        self.forget_logins(&alone.lock).await?;
        let declared = self.declared(slug);
        let mut env = wanted.env;
        env.retain(|key, _| declared.contains(key));
        let spec = NativeDeploySpec {
            slug: slug.clone(),
            service: NativeService::from_catalog(&wanted.service.raw),
            env,
            expected_container: None,
            admin_approval: approval,
            leaving: None,
            cancel: wanted.asked.cancel.clone(),
            stopped_by_user: Arc::clone(&wanted.asked.by_user),
        };
        let provider = self.provider()?;
        let source = spec
            .service
            .native_binary_for(&self.platform.0, &self.platform.1);
        let source = source.map(|b| b.url.clone()).unwrap_or_default();
        record_runtime_event(&self.app, slug, "pull_start", &source);
        let app = Arc::clone(&self.app);
        let progress = |text: String| record_runtime_event(&app, slug, "runtime_progress", &text);
        let saves = Self::save_a_stop_at_once(provider, &alone.lock, wanted.asked);
        let mut saves = saves.await;
        let done = provider.deploy(&alone.lock, &spec, Some(&progress)).await;
        // From here on nothing else writes, and nothing else has the lock.
        saves.shutdown().await;
        let is_stopped = wanted.asked.is_ended_by_the_user();
        if is_stopped {
            self.save_the_stop(provider, &alone.lock, slug).await;
        }
        let info = match done {
            Ok(info) => info,
            Err(NativeError::StopRequested) if let Some(why) = wanted.asked.ended() => {
                return Err(why);
            }
            Err(e) => {
                let e = self.text_of(slug, e);
                record_runtime_event(&self.app, slug, "deploy_error", &e);
                // The one from before can be stopped now.
                let _ = self.write_row(slug);
                return Err(e);
            }
        };
        let row = match is_stopped {
            // It got its new program, and the list says what became of that.
            true => get_deployment(&self.app, slug)?
                .ok_or_else(|| say("go.runtime.start.stopped", &[]))?,
            false => self.save_row(&info)?,
        };
        record_runtime_event(&self.app, slug, "deployed", &info.container_id);
        Ok(row)
    }

    /// The end of the old program and an answer of the firewall can take longer than a close of the
    /// app waits, so a stop by the user is in the list at once. While that fails, it is tried again.
    /// Once it is there nothing has to look again, because what the deploy writes after that has the
    /// same wish: see [`NativeDeploySpec::stopped_by_user`].
    ///
    /// It is a task of its own, because the firewall of Windows blocks the thread of the deploy. The
    /// task has its first turn before this returns: until then that thread alone could run it. It
    /// ends when the answer is dropped.
    async fn save_a_stop_at_once(
        provider: &Arc<NativeProvider>,
        held: &Arc<ServiceLock>,
        asked: &Asked,
    ) -> JoinSet<()> {
        let (provider, held) = (Arc::clone(provider), Arc::clone(held));
        let (cancel, by_user) = (asked.cancel.clone(), Arc::clone(&asked.by_user));
        let (tell, has_begun) = tokio::sync::oneshot::channel();
        let mut task = JoinSet::new();
        task.spawn(async move {
            let _ = tell.send(());
            cancel.cancelled().await;
            if !by_user.load(Ordering::SeqCst) {
                return;
            }
            while Self::save_the_wish(&provider, &held, held.slug())
                .await
                .is_err()
            {
                tokio::time::sleep(SAVE_AGAIN).await;
            }
        });
        let _ = has_begun.await;
        task
    }

    /// The user stopped or removed the held service while it was deployed, and that change waits
    /// for the lock. A round of [`Self::look_after`] can get the lock first, and when the app closes
    /// that change never gets it. So the deploy saves the stop, before it ends what runs: a close
    /// does not wait long for that.
    async fn save_the_stop(&self, provider: &NativeProvider, held: &ServiceLock, slug: &str) {
        // With an error the stop saves it again, and says what is wrong if that still fails.
        if let Ok(false) = Self::save_the_wish(provider, held, slug).await {
            return;
        }
        if let Err(e) = provider.stop(held, slug, self.stop_secs(slug)).await {
            let e = self.text_of(slug, e);
            record_runtime_event(&self.app, slug, "stop_error", &e);
            self.app.tell(&e);
        }
        let _ = self.write_row(slug);
    }

    /// `false` when the list does not have the service, and then nothing is written.
    async fn save_the_wish(
        provider: &NativeProvider,
        held: &ServiceLock,
        slug: &str,
    ) -> Result<bool, NativeError> {
        if !provider.read_registry()?.entries.contains_key(slug) {
            return Ok(false);
        }
        provider.want_stopped(held).await?;
        Ok(true)
    }

    fn save_row(&self, info: &NativeInfo) -> Result<DeploymentRecord, String> {
        upsert_deployment(
            &self.app,
            &info.slug,
            &info.container_id,
            &info.name,
            &info.image,
            &info.status,
            NATIVE_RUNTIME_KIND,
            "",
            1,
        )
    }

    pub fn logs(&self, slug: &str, lines: usize) -> Result<String, String> {
        Ok(self.provider()?.logs(slug, lines))
    }

    /// Everything that runs on this computer: `docker` is what Docker answered, and the programs
    /// come after it (Go `Manager.List`). One that is in both is there twice, as in Go.
    ///
    /// When one of the two cannot be listed, this has the other alone, but only while nothing is
    /// known to be in the first. Else it is an error: a list without those would say that they
    /// are gone.
    pub(crate) fn beside(
        &self,
        docker: Result<Vec<ContainerInfo>, String>,
    ) -> Result<Vec<ContainerInfo>, String> {
        let programs = self.measured();
        if let Ok(docker) = &docker {
            self.docker_had_some
                .store(!docker.is_empty(), Ordering::Relaxed);
        }
        let (mut all, programs) = match (docker, programs) {
            (Ok(docker), Ok(programs)) => (docker, programs),
            (Err(_), Ok(programs)) if !self.in_docker()? => (Vec::new(), programs),
            (Ok(docker), Err(_)) if !self.known_in(PROGRAMS_KNOWN)? => (docker, Vec::new()),
            (Err(e), _) | (_, Err(e)) => return Err(e),
        };
        all.extend(programs.into_iter().map(|p| ContainerInfo {
            slug: p.slug,
            container_id: p.container_id,
            name: p.name,
            image: p.image,
            status: p.status,
            instance: 1,
            cpu_percent: p.usage.cpu_percent.unwrap_or_default(),
            cpu_known: p.usage.cpu_percent.is_some(),
            memory_mb: p.usage.memory_mb.unwrap_or_default(),
            memory_known: p.usage.memory_mb.is_some(),
            ..ContainerInfo::default()
        }));
        Ok(all)
    }

    /// What the programs do and use now. The rows get the figures too, and have none while the list
    /// cannot be read.
    fn measured(&self) -> Result<Vec<NativeInfo>, String> {
        let list = self
            .provider()
            .and_then(|p| p.measured().map_err(|e| e.to_string()));
        let list = list.inspect_err(|_| {
            let rows = list_deployments(&self.app).unwrap_or_default();
            for row in rows.iter().filter(|r| r.runtime == NATIVE_RUNTIME_KIND) {
                self.app.note_usage(&row.slug, None, None);
            }
        })?;
        // A row can be the one of a container, although an ended program is in the list as well.
        let here = self.names().unwrap_or_default();
        for program in list.iter().filter(|p| here.contains(&p.slug)) {
            let usage = program.usage;
            self.app
                .note_usage(&program.slug, usage.cpu_percent, usage.memory_mb);
        }
        Ok(list)
    }

    /// A copy can be in Docker without a row, so what Docker said last counts too.
    pub(crate) fn in_docker(&self) -> Result<bool, String> {
        match self.docker_had_some.load(Ordering::Relaxed) {
            true => Ok(true),
            false => self.known_in(DOCKER_HAS_SOME),
        }
    }

    fn known_in(&self, question: &str) -> Result<bool, String> {
        let read = self.app.with_store(|store| {
            let row = store.connection().query_row(question, [], |r| r.get(0));
            row.map_err(|e| format!("read the services: {e}"))
        });
        read?
    }

    /// Write into the rows which programs run now. A service that somebody changes keeps its row
    /// until the next look.
    pub fn refresh(&self) -> Result<(), String> {
        let written = self.write_rows();
        // A row that changed has no figures any more. Without them the rows are right all the same.
        let _ = self.measured();
        written
    }

    fn write_rows(&self) -> Result<(), String> {
        let provider = self.provider()?;
        for slug in self.names()? {
            if let Ok(_held) = provider.locks().try_lock(&slug) {
                self.write_row(&slug)?;
            }
        }
        Ok(())
    }

    /// The row of `slug`, whose lock the caller has.
    fn write_row(&self, slug: &str) -> Result<(), String> {
        let list = self.provider()?.list().map_err(|e| e.to_string())?;
        let row = get_deployment(&self.app, slug)?;
        if row
            .as_ref()
            .is_some_and(|r| r.runtime != NATIVE_RUNTIME_KIND)
        {
            return Ok(());
        }
        let Some(now) = list.iter().find(|p| p.slug == slug) else {
            return match row {
                Some(row) if row.status != MISSING => {
                    update_deployment_status(&self.app, slug, MISSING)
                }
                _ => Ok(()),
            };
        };
        let same = |r: &DeploymentRecord| {
            r.status == now.status && r.container_id == now.container_id && r.image == now.image
        };
        if row.as_ref().is_some_and(same) {
            return Ok(());
        }
        self.save_row(now).map(drop)
    }

    /// Stop what runs from this computer's own IP while only proxies may be used. It stays
    /// stopped until the user starts it.
    pub(crate) async fn hold_direct(&self) {
        if !matches!(self.app.proxied_only(), Ok(true)) {
            return;
        }
        let Ok(provider) = self.provider() else {
            return;
        };
        let Ok(list) = provider.list() else {
            return;
        };
        for program in list.iter().filter(|p| p.status == RUNNING) {
            let slug = &program.slug;
            // A change that has it is refused from this IP already.
            let Ok(held) = provider.locks().try_lock(slug) else {
                continue;
            };
            match provider.stop(&held, slug, self.stop_secs(slug)).await {
                Ok(()) => {
                    self.is_fine(slug, "stop_error");
                    let _ = update_deployment_status(&self.app, slug, STOPPED);
                    let why = self.docker.direct_start_allowed(slug, None).err();
                    let why = why.map(|e| e.to_string()).unwrap_or_default();
                    record_runtime_event(&self.app, slug, "stopped", &why);
                    self.app.emit_changed();
                }
                Err(e) => self.failed(slug, "stop_error", &e.to_string()),
            }
        }
    }

    /// Look after what shall run. What runs already goes on, and this process starts it again when
    /// it ends. What does not run is started, as after a restart of the computer. What the user
    /// stopped stays stopped.
    ///
    /// The list says which process each program has. Nothing starts while [`may_start`] says no,
    /// nor a service that somebody changes or removes now: that one has its lock.
    pub async fn look_after(&self) {
        let Ok(provider) = self.provider() else {
            return;
        };
        let entries = match provider.read_registry() {
            Ok(list) => list.entries,
            Err(e) => {
                self.app.tell(&e.to_string());
                return;
            }
        };
        let cancel = self.app.cancellation_token();
        for slug in entries.into_keys() {
            if cancel.is_cancelled() {
                return;
            }
            let before = get_deployment(&self.app, &slug);
            if let Ok(held) = provider.locks().try_lock(&slug) {
                let left = self.look_after_one(provider, Arc::new(held), &slug).await;
                if left {
                    if let Err(e) = provider.take_over_slug(&slug).await {
                        let e = self.text_of(&slug, e);
                        self.failed(&slug, "takeover_error", &e);
                    }
                    // It can have another process now.
                    if let Ok(_held) = provider.locks().try_lock(&slug) {
                        let _ = self.write_row(&slug);
                    }
                }
            }
            if before != get_deployment(&self.app, &slug) {
                self.app.emit_changed();
            }
        }
    }

    /// Under the lock, so that what is read here is what the last change left. Answers whether it
    /// runs and nobody looks after it.
    async fn look_after_one(
        &self,
        provider: &Arc<NativeProvider>,
        held: Arc<ServiceLock>,
        slug: &str,
    ) -> bool {
        if !matches!(self.runs_here(slug), Ok(true)) {
            return false;
        }
        if provider.is_supervised(slug) {
            self.is_fine(slug, "start_error");
            self.is_fine(slug, "takeover_error");
        }
        // What cannot be settled now is looked at again in the next round.
        let _ = provider.settle_start(&held, slug).await;
        // While it may not start, its entry stays as it is, and what runs is looked after.
        let may = may_start(held.app_dir());
        if may.is_ok()
            && let Err(e) = self.forget_logins(&held).await
        {
            self.app.tell(&e);
            let _ = self.write_row(slug);
            return false;
        }
        let list = provider.read_registry();
        let wanted = list.is_ok_and(|l| l.entries.get(slug).is_some_and(|e| e.desired != STOPPED));
        let list = provider.list().unwrap_or_default();
        let runs = |status: &str| list.iter().any(|p| p.slug == slug && p.status == status);
        // The provider ended it: what still runs is the user's to start or to remove.
        let ours = wanted
            && !provider.is_supervised(slug)
            && !self.app.discontinued(slug)
            && matches!(self.app.proxied_only(), Ok(false));
        if ours && runs(STOPPED) {
            let started = match may {
                Ok(()) => provider.start(&held, slug).await,
                Err(why) => Err(NativeError::NotNow(why)),
            };
            match started {
                Ok(()) => record_runtime_event(&self.app, slug, "started", ""),
                Err(e) => {
                    let e = self.text_of(slug, e);
                    self.failed(slug, "start_error", &e);
                }
            }
        }
        let _ = self.write_row(slug);
        ours && runs(RUNNING)
    }

    /// This process ends. The programs go on, and the next one looks after them.
    pub(crate) async fn let_go(&self) {
        if let Some(provider) = self.provider.get() {
            provider.detach_all().await;
        }
    }

    /// Each round fails for the same reason, so it is noted once. Another reason is noted too, and so
    /// is the same one after the service was fine in between: see [`Self::is_fine`].
    fn failed(&self, slug: &str, event: &'static str, why: &str) {
        if !self.app.tell(why) {
            return;
        }
        let mut noted = self.noted.lock().unwrap_or_else(PoisonError::into_inner);
        let before = noted.insert((slug.to_owned(), event), why.to_owned());
        drop(noted);
        if before.as_deref() != Some(why) {
            record_runtime_event(&self.app, slug, event, why);
        }
    }

    /// The step behind `event` is done for `slug`, so its next failure is a new one.
    fn is_fine(&self, slug: &str, event: &'static str) {
        let mut noted = self.noted.lock().unwrap_or_else(PoisonError::into_inner);
        noted.remove(&(slug.to_owned(), event));
    }
}

/// The number and the start of each process that an earlier version noted in the list.
fn left_by_an_earlier_version(app_dir: &Path) -> Result<BTreeSet<(i32, String)>, String> {
    let list = load_native_registry(app_dir)?.unwrap_or_default();
    let all = list.entries.into_values();
    let others = all.filter(|e| e.pid > 0 && !is_of_this_version(e));
    Ok(others.map(|e| (e.pid, e.started_at)).collect())
}

/// The earlier version writes whole seconds. So a start in the same second can be a later one, and
/// only an earlier second is surely before.
fn is_before(start: &str, opened: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(start)
        .is_ok_and(|start| start.timestamp() < opened.timestamp())
}

fn has_program(service: &ServiceRecord, (os, arch): &(String, String)) -> bool {
    !service.custom
        && NativeService::from_catalog(&service.raw)
            .native_binary_for(os, arch)
            .is_some()
}

impl Desktop {
    /// Remove a service that runs without Docker, for a user who confirmed what the plan said.
    pub(crate) async fn remove_program(
        &self,
        alone: Alone,
        slug: &str,
        asked: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        self.native.remove(alone, slug).await?;
        // It has no volume, so none can be left.
        Ok(RemovalResult {
            checked: asked.check_volumes.is_some(),
            ..RemovalResult::default()
        })
    }

    /// Look after the programs in each round, at once after a start of the app.
    pub(crate) async fn keep_the_programs(self) {
        let cancel = self.app.cancellation_token();
        let mut tick = self.rounds(true);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                break;
            };
            (self.parts.each_round)(&self.app, "programs");
            self.native.look_after().await;
        }
        self.native.let_go().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_native::native::{build_native_env, is_hex_sha256, launch_args};
    use cashpilot_desktop_services::catalog_view::shipped;

    /// Nothing without a checksum is downloaded or started, so each program needs one.
    #[test]
    fn every_program_of_the_catalog_has_a_checksum() {
        let catalog = DesktopCatalogProvider::new(shipped().catalog());
        let programs: Vec<_> = catalog
            .list_visible()
            .iter()
            .flat_map(|s| NativeService::from_catalog(&s.raw).binaries)
            .collect();
        assert!(!programs.is_empty());
        for program in programs {
            assert!(is_hex_sha256(&program.sha256), "{}", program.url);
        }
    }

    /// Mysterium offers several service types. CashPilot runs only the ones that it supports.
    #[test]
    fn each_mysterium_program_runs_the_supported_service_types() {
        let catalog = DesktopCatalogProvider::new(shipped().catalog());
        let service = NativeService::from_catalog(&catalog.get("mysterium").unwrap().raw);
        let systems: BTreeSet<_> = service.binaries.iter().map(|b| b.os.as_str()).collect();
        assert_eq!(systems, BTreeSet::from(["darwin", "linux", "windows"]));
        let env = build_native_env(&service, &Default::default(), "computer");
        for program in &service.binaries {
            let args = launch_args(program, &service, &env);
            let options = args.split(|arg| arg == "service").nth(1).unwrap();
            let types = "--active-services=data_transfer,dvpn,monitoring".to_owned();
            assert!(options.contains(&types), "{} {args:?}", program.url);
            let userspace = args[0] == "--userspace";
            assert_eq!(userspace, program.os == "windows", "{args:?}");
        }
    }

    /// The list of the earlier version has whole seconds.
    #[test]
    fn a_start_in_the_second_of_the_opening_was_not_there_before() {
        let opened = "2026-01-02T12:00:00.100Z".parse().unwrap();
        for (start, before) in [
            ("2026-01-02T11:59:59Z", true),
            ("2026-01-02T12:59:59+01:00", true),
            ("2026-01-02T12:00:00Z", false),
            ("2026-01-02T12:00:01Z", false),
            ("", false),
        ] {
            assert_eq!(is_before(start, opened), before, "{start}");
        }
    }

    /// A program that starts right now is one of this version, also when the list has no more
    /// about it. Else a start at that moment would say that the folder was not checked.
    #[test]
    fn a_program_that_starts_is_not_one_of_an_earlier_version() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("native")).unwrap();
        for (mark, found) in [("starting", 0), ("ownGroup", 0), ("unknown", 1)] {
            let list = serde_json::json!({"entries": {"demo": {
                "slug": "demo", "pid": 7, "desired": "running", mark: true,
            }}});
            std::fs::write(dir.path().join("native/state.json"), list.to_string()).unwrap();
            let others = left_by_an_earlier_version(dir.path()).unwrap();
            assert_eq!(others.len(), found, "{mark}");
        }
    }
}
