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
use cashpilot_desktop_native::firewall::{
    AdminStep, HostFirewall, NativeFirewall, name_admin_approval,
};
use cashpilot_desktop_native::native::{
    Downloader, NATIVE_RUNTIME_KIND, NativeDeploySpec, NativeError, NativeInfo, NativeProvider,
    NativeService, go_os_arch, stop_timeout_seconds,
};
use cashpilot_desktop_runtime::handover::start::unfinished_takeover;
use cashpilot_desktop_runtime::service_lock::ServiceLock;
use cashpilot_desktop_services::lifecycle::{
    RemovalRequest, delete_deployment_record, get_deployment, list_deployments,
    record_runtime_event, update_deployment_status, upsert_deployment,
};
use cashpilot_desktop_services::{DesktopCatalogProvider, ServiceRecord};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const RUNNING: &str = "running";
const STOPPED: &str = "stopped";
/// The word of a refresh for a service whose row has nothing behind it any more.
const MISSING: &str = "missing";
/// After this time a person who waits for another change reads that.
const SAY_WAITING: Duration = Duration::from_secs(1);

/// What a test gives itself.
pub struct NativeParts {
    /// The system and the processor, in the words of the catalog.
    pub platform: (String, String),
    pub firewall: Arc<dyn NativeFirewall>,
    pub downloader: Arc<dyn Downloader>,
}

impl NativeParts {
    pub fn product() -> Self {
        let (os, arch) = go_os_arch();
        Self {
            platform: (os.to_owned(), arch.to_owned()),
            firewall: Arc::new(HostFirewall(ThisFirewall)),
            downloader: Arc::new(Download::product()),
        }
    }
}

/// The user asks for this service to run.
pub(crate) struct Wanted<'a> {
    pub service: &'a ServiceRecord,
    pub env: BTreeMap<String, String>,
    /// The change of the firewall that the user said yes to.
    pub approval: Option<AdminStep>,
}

struct Opened {
    dir: PathBuf,
    provider: Arc<NativeProvider>,
}

pub struct Native {
    app: Arc<DesktopApp>,
    docker: LiveDocker,
    catalog: Arc<DesktopCatalogProvider>,
    platform: (String, String),
    firewall: Arc<dyn NativeFirewall>,
    downloader: Arc<dyn Downloader>,
    opened: OnceLock<Opened>,
    /// The programs that this process started. The engine starts one of them again by itself, and
    /// waits longer each time.
    ours: Mutex<BTreeSet<String>>,
}

/// The service is held, and a shutdown waits for the step.
struct Alone {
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
            opened: OnceLock::new(),
            ours: Mutex::default(),
        }
    }

    /// Say where the data folder is. Nothing is read or started yet.
    pub(crate) fn open(&self, app_dir: &Path) {
        self.opened.get_or_init(|| {
            let mut provider = NativeProvider::new(
                app_dir,
                Arc::new(self.docker.clone()),
                Arc::clone(&self.firewall),
                Arc::clone(&self.downloader),
            );
            provider.set_platform(&self.platform.0, &self.platform.1);
            let app = Arc::downgrade(&self.app);
            provider.set_event_recorder(move |slug, event, detail| {
                if let Some(app) = app.upgrade() {
                    record_runtime_event(&app, slug, event, detail);
                }
            });
            Opened {
                dir: app_dir.to_owned(),
                provider: Arc::new(provider),
            }
        });
    }

    fn provider(&self) -> Result<&Arc<NativeProvider>, String> {
        self.app.ready()?;
        let opened = self.opened.get();
        opened
            .map(|o| &o.provider)
            .ok_or_else(|| say("go.runtime.lock.starting", &[]))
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
        let slug = &service.slug;
        if self.runs_here(slug)? {
            return Ok(true);
        }
        let own_image = image.is_some_and(|i| !i.trim().is_empty());
        if own_image
            || !has_program(service, &self.platform)
            || get_deployment(&self.app, slug)?.is_some()
            || self.app.routed_services()?.contains(slug)
        {
            return Ok(false);
        }
        Ok(!self.docker_has(slug).await?)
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

    /// Whether something may be started in this data folder now. An earlier version can come back,
    /// so it is asked before each start, and never kept.
    fn may_start(&self) -> Result<(), String> {
        let opened = self.opened.get();
        let opened = opened.ok_or_else(|| say("go.runtime.lock.starting", &[]))?;
        match unfinished_takeover(&opened.dir) {
            Ok(false) => Ok(()),
            Ok(true) => Err("the takeover of an earlier version is not finished".to_owned()),
            Err(stop) => Err(stop.cause),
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

    /// Do `step` of `slug`, and note how it ended: `done`, or `failed` with the reason.
    async fn change<F>(
        &self,
        slug: &str,
        (done, failed): (&str, &str),
        status: &str,
        step: impl FnOnce(Arc<NativeProvider>, Arc<ServiceLock>, i64) -> F,
    ) -> Result<(), String>
    where
        F: Future<Output = Result<(), NativeError>>,
    {
        let alone = self.alone(slug).await?;
        if status == RUNNING {
            self.may_start()?;
        }
        let provider = Arc::clone(self.provider()?);
        let step = step(provider, Arc::clone(&alone.lock), self.stop_secs(slug)).await;
        if let Err(e) = step {
            let e = self.text_of(slug, e);
            record_runtime_event(&self.app, slug, failed, &e);
            // A stop or a restart that failed can have ended the program all the same.
            let _ = self.write_row(slug);
            return Err(e);
        }
        if status == RUNNING {
            self.note_ours(slug);
        }
        // It has another process now, or none.
        self.write_row(slug)?;
        record_runtime_event(&self.app, slug, done, "");
        Ok(())
    }

    fn note_ours(&self, slug: &str) {
        self.ours().insert(slug.to_owned());
    }

    fn ours(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.ours.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn text_of(&self, slug: &str, e: NativeError) -> String {
        match e {
            NativeError::Firewall(e) => name_admin_approval(e, &self.name_of(slug)).to_string(),
            e => e.to_string(),
        }
    }

    pub async fn start(&self, slug: &str) -> Result<(), String> {
        let events = ("started", "start_error");
        self.change(slug, events, RUNNING, |p, held, _| async move {
            p.start(&held, slug).await
        })
        .await
    }

    pub async fn stop(&self, slug: &str) -> Result<(), String> {
        self.ours().remove(slug);
        let events = ("stopped", "stop_error");
        self.change(slug, events, STOPPED, |p, held, secs| async move {
            p.stop(&held, slug, secs).await
        })
        .await
    }

    pub async fn restart(&self, slug: &str) -> Result<(), String> {
        let events = ("restarted", "restart_error");
        self.change(slug, events, RUNNING, |p, held, secs| async move {
            p.restart(&held, slug, secs).await
        })
        .await
    }

    /// Stop `slug` and delete its program, its log, its rule of the firewall and its row.
    pub async fn remove(&self, slug: &str) -> Result<(), String> {
        let alone = self.alone(slug).await?;
        self.ours().remove(slug);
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

    /// Download the program of the service if it is not there yet, and run it.
    pub(crate) async fn deploy(&self, wanted: Wanted<'_>) -> Result<DeploymentRecord, String> {
        let slug = &wanted.service.slug;
        let alone = self.alone(slug).await?;
        self.may_start()?;
        // It waited, and somebody can have deployed it in Docker meanwhile.
        if !self.takes(wanted.service, None).await? {
            let name = [("name", wanted.service.name.as_str())];
            return Err(say("go.runtime.native.changeRunning", &name));
        }
        let spec = NativeDeploySpec {
            slug: slug.clone(),
            service: NativeService::from_catalog(&wanted.service.raw),
            env: wanted.env,
            expected_container: None,
            admin_approval: wanted.approval,
            leaving: None,
        };
        let provider = self.provider()?;
        let source = spec
            .service
            .native_binary_for(&self.platform.0, &self.platform.1);
        let source = source.map(|b| b.url.clone()).unwrap_or_default();
        record_runtime_event(&self.app, slug, "pull_start", &source);
        let app = Arc::clone(&self.app);
        let progress = |text: String| record_runtime_event(&app, slug, "runtime_progress", &text);
        let info = match provider.deploy(&alone.lock, &spec, Some(&progress)).await {
            Ok(info) => info,
            Err(e) => {
                let e = self.text_of(slug, e);
                record_runtime_event(&self.app, slug, "deploy_error", &e);
                // The one from before can be stopped now.
                let _ = self.write_row(slug);
                return Err(e);
            }
        };
        self.note_ours(slug);
        let row = self.save_row(&info)?;
        record_runtime_event(&self.app, slug, "deployed", &info.container_id);
        Ok(row)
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

    /// The programs as a list of containers would have them.
    pub(crate) fn as_containers(&self) -> Vec<ContainerInfo> {
        let list = self
            .provider()
            .and_then(|p| p.list().map_err(|e| e.to_string()));
        let on_docker = |slug: &str| !self.runs_here(slug).unwrap_or(false);
        let list = list.unwrap_or_default().into_iter();
        list.filter(|p| !on_docker(&p.slug))
            .map(|p| ContainerInfo {
                slug: p.slug,
                container_id: p.container_id,
                name: p.name,
                image: p.image,
                status: p.status,
                instance: 1,
                ..ContainerInfo::default()
            })
            .collect()
    }

    /// Write into the rows which programs run now. A service that somebody changes keeps its row
    /// until the next look.
    pub fn refresh(&self) -> Result<(), String> {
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
            self.ours().remove(slug);
            match provider.stop(&held, slug, self.stop_secs(slug)).await {
                Ok(()) => {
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

    /// Start what shall run and does not, as after a restart of the computer or when it ended
    /// while no window and no helper was there. What the user stopped stays stopped.
    ///
    /// The list says which process each program has, and only one that is gone is started. Nothing
    /// starts while [`Native::may_start`] says no, nor a service that somebody changes or removes
    /// now: that one has its lock.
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
            if let Ok(held) = provider.locks().try_lock(&slug) {
                self.look_after_one(provider, Arc::new(held), &slug).await;
            }
        }
    }

    /// Under the lock, so that what is read here is what the last change left.
    async fn look_after_one(
        &self,
        provider: &Arc<NativeProvider>,
        held: Arc<ServiceLock>,
        slug: &str,
    ) {
        if !matches!(self.runs_here(slug), Ok(true)) {
            return;
        }
        let list = provider.read_registry();
        let wanted = list.is_ok_and(|l| l.entries.get(slug).is_some_and(|e| e.desired != STOPPED));
        let list = provider.list().unwrap_or_default();
        let ended = list.iter().any(|p| p.slug == slug && p.status == STOPPED);
        let again = wanted && ended && !self.ours().contains(slug);
        // The provider ended it: what still runs is the user's to start or to remove.
        if again && !self.app.discontinued(slug) && matches!(self.app.proxied_only(), Ok(false)) {
            let done = match self.may_start() {
                Ok(()) => {
                    let done = provider.start(&held, slug).await;
                    done.map_err(|e| self.text_of(slug, e))
                }
                Err(why) => Err(why),
            };
            match done {
                Ok(()) => {
                    self.note_ours(slug);
                    record_runtime_event(&self.app, slug, "started", "");
                }
                Err(e) => self.failed(slug, "start_error", &e),
            }
        }
        let before = get_deployment(&self.app, slug);
        let _ = self.write_row(slug);
        let after = get_deployment(&self.app, slug);
        if before != after {
            self.app.emit_changed();
        }
    }

    /// Each round fails for the same reason, so it is noted once.
    fn failed(&self, slug: &str, event: &str, why: &str) {
        if self.app.tell(why) {
            record_runtime_event(&self.app, slug, event, why);
        }
    }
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
        slug: &str,
        asked: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        self.native.remove(slug).await?;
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
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            (self.parts.each_round)(&self.app, "programs");
            self.native.look_after().await;
        }
    }
}
