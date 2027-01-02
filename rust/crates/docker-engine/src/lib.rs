//! Real Docker Engine client (`cashpilot-docker-engine`), implementing B19b rows
//! R35 (Unix socket, Windows npipe, TCP/TLS, SSH), R41 (container drift detection),
//! and R42 (host GPU detection for miners).

#![deny(unsafe_code)]

pub mod api;
pub mod drift;
pub mod exec;
pub mod fence;
pub mod gpu;
pub mod host;
#[cfg(test)]
mod memory_net;
pub mod session;
pub mod settle;
pub mod transport;
pub mod wallet;

pub use api::{
    DEFAULT_PIDS_LIMIT, DESKTOP_RUNTIME_LABEL, LABEL_CPU_SHARES_HINT, LABEL_CUSTOM,
    LABEL_DISABLE_INIT_HINT, LABEL_ENTRYPOINT_HINT, LABEL_FENCE_GATED, LABEL_GATE, LABEL_GATE_OF,
    LABEL_INSTANCE, LABEL_MANAGED, LABEL_MEM_LIMIT_HINT, LABEL_MEM_RESERVATION_HINT,
    LABEL_OOM_SCORE_ADJ_HINT, LABEL_PROXY, LABEL_ROLE, LABEL_RUNTIME, LABEL_RUNTIME_HINT,
    LABEL_SERVICE, LABEL_VERSION, PIDS_LIMIT_ENV, ROLE_TUNNEL, SET_ASIDE_SUFFIX, boots_init_system,
    brings_own_init, check_desktop_owned, check_pull_stream_errors, container_name,
    demux_docker_logs, effective_pids_limit, is_desktop_container, is_other_cashpilot_container,
    is_proxied, log_tail, normalize_instance, other_owner, parse_memory_bytes,
};
pub use api::{
    DeployContext, FENCE_DNS, FENCE_NETWORK, LABEL_NETWORK_MODE_HINT, Notes, is_volumes_left,
    only_on_fence, recover_set_aside,
};
use cashpilot_desktop_app::traits::StartPrograms;
pub use cashpilot_desktop_native::secretenv;
pub use drift::{
    CatalogDockerSpec, CatalogEnvField, CatalogUdpPortRange, CatalogUiPort, ContainerShape,
    DEFAULT_STOP_TIMEOUT_SECS, LABEL_DEPLOYED_BY, OWN_IMAGE_PREFIX, image_for_arch, loose_mounts,
    normalize_arch_family, repo_digest, shape_drift, shape_fingerprint,
};
pub use gpu::{
    DaemonFacts, GPU_ENV_PREFIX, GPU_VENDORS, GpuGrant, GpuResources, GpuVendorInfo, HostGpus,
    KFD_DEVICE, NVIDIA_VISIBLE_DEVICES, NVIDIA_VISIBLE_VOID, apply_nvidia_void_stamp,
    build_gpu_resources, host_gpu_devices, host_gpu_devices_on, is_allowed_device,
    is_allowed_render_node, is_serial_device, local_daemon_host, read_host_gpus,
    read_host_gpus_from, same_kernel, stamp_gpu_env, with_gpu_hint,
};
pub use host::{
    DEFAULT_PODMAN_SOCKET, DEFAULT_UNIX_SOCKET, DEFAULT_WINDOWS_NPIPE, EndpointTarget, HostError,
    ResolveEnv, ResolvedEndpoint, TlsPaths, check_not_proxied, fallback_candidates,
    normalize_npipe, parse_host_uri, podman_candidates, resolve_endpoint, resolve_endpoint_with,
    ssh_command_args,
};
pub use session::{EngineRef, EngineSession, SessionError, SocketId};
pub use settle::{
    HoldMarks, IMAGE_UPDATE_UNDONE_PREFIX, LABEL_HEALTH_SIGNALS_HINT, SettleSignal, SettleTiming,
    SettlingMarks, Warnings, is_image_update_undone,
};
pub use transport::{DIAL_TIMEOUT, HttpResponse, PinnedConnection, TransportError};
pub use wallet::{
    ENV_WALLET_PHRASE, ENV_WALLET_STORED, LABEL_SEED_FILE_HINT, LABEL_WALLET_HELPER,
    LABEL_WALLET_MODE_HINT, SIA_WORDS, SeedFileHint, WALLET_GENERATE, WALLET_IMPORT, WALLET_KEEP,
    check_wallet_request, normalize_phrase, phrase_problem,
};

use cashpilot_desktop_app::engine_state::{DockerEvidence, EndpointState, HostHints};
use cashpilot_desktop_app::{
    Back, BoundContainerSession, BoxFuture, ContainerDetails, ContainerError, ContainerEvent,
    ContainerInfo, ContainerRuntime, ContainerStats, DeploySpec, DirectHold, DirectServices,
    DirectSettled, HeldSlug, LocalImage, OpenDeploys, Recovery, RemovalPlan, RemovalResult,
    RemoveOptions, RuntimeStatus, Settled, StartGate, StopNote, WalletFile, WalletWords,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Production Docker Engine implementation of [`ContainerRuntime`].
#[derive(Debug, Clone)]
pub struct DockerEngine {
    /// Where it is. `None`: that is looked up in `env` for each session.
    endpoint: Option<ResolvedEndpoint>,
    env: ResolveEnv,
    /// The only engine that a session may be with. See [`Self::only_on`].
    only: Option<String>,
    first: Arc<FirstPass>,
    settling: Arc<OpenDeploys>,
    warnings: Arc<Warnings>,
    holds: HoldMarks,
    timing: SettleTiming,
    programs: StartPrograms,
    /// The ID of the container that the next [`ContainerRuntime::stats`] begins with.
    stats_first: Arc<std::sync::Mutex<Option<String>>>,
    closing: session::Closing,
}

/// A [`DockerEngine`] that changes something on one engine only, made by [`DockerEngine::only_on`].
/// What works on notes or on many containers takes this, so that it always says whose they are.
#[derive(Debug, Clone)]
pub struct OneEngine {
    engine: DockerEngine,
    name: String,
}

impl OneEngine {
    pub fn engine(&self) -> &DockerEngine {
        &self.engine
    }

    /// The folder of its notes.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Which engine was put in order since the app started, or since another one is at the address:
/// what may not run from this computer's own IP is held, and deploys that did not finish are
/// settled.
#[derive(Debug, Default)]
struct FirstPass {
    needed: std::sync::atomic::AtomicBool,
    done: std::sync::Mutex<Option<String>>,
}

/// The name of the folder with what is noted about the engine of `session`.
fn folder(session: &EngineSession) -> String {
    host::engine_folder(&session.engine_ref().daemon_id, session.target())
}

/// The notes for one session. They stay with the engine that it was opened to.
struct SessionNotes {
    settling: OpenDeploys,
    holds: HoldMarks,
    warnings: Arc<Warnings>,
}

impl SessionNotes {
    fn all(&self) -> Notes<'_> {
        Notes {
            settling: &self.settling,
            holds: &self.holds,
            warnings: &self.warnings,
        }
    }
}

impl DockerEngine {
    /// The Docker that the user has. Where it is, is looked up for each session: it can be
    /// installed, or another one chosen, while the app runs.
    pub fn from_env() -> Self {
        Self::found_in(ResolveEnv::from_process())
    }

    /// [`Self::from_env`], for the environment `env`.
    pub fn found_in(env: ResolveEnv) -> Self {
        Self::at(None, env)
    }

    /// Construct a `DockerEngine` pointing at an explicit [`ResolvedEndpoint`].
    pub fn with_endpoint(endpoint: ResolvedEndpoint, env: ResolveEnv) -> Self {
        Self::at(Some(endpoint), env)
    }

    fn at(endpoint: Option<ResolvedEndpoint>, env: ResolveEnv) -> Self {
        let settling = Arc::new(OpenDeploys::default());
        Self {
            endpoint,
            env,
            only: None,
            first: Arc::default(),
            holds: HoldMarks::of(settling.engine()),
            settling,
            warnings: Arc::new(Warnings::default()),
            timing: SettleTiming::default(),
            programs: StartPrograms::built(),
            stats_first: Arc::default(),
            closing: session::Closing::default(),
        }
    }

    /// When `app` ends, no question to Docker waits longer than a moment for its answer, in no
    /// step and on no clone of this. A change that was sent is still waited for.
    pub fn ends_with(&self, app: CancellationToken) {
        self.closing.set(app);
    }

    /// The same Docker, but only while it is `engine`, the name that [`Self::engine_now`] gave.
    /// When another one answers at the address, each call is an error and changes nothing there.
    pub fn only_on(&self, engine: &str) -> OneEngine {
        OneEngine {
            engine: Self {
                only: Some(engine.to_owned()),
                ..self.clone()
            },
            name: engine.to_owned(),
        }
    }

    /// `session`, unless another engine answers than the one of [`Self::only_on`].
    async fn wanted(&self, session: EngineSession) -> Result<EngineSession, ContainerError> {
        if self
            .only
            .as_ref()
            .is_some_and(|only| *only != folder(&session))
        {
            session.close().await;
            return Err(fence::starting());
        }
        Ok(session)
    }

    /// Keep the deploys that are not finished in `dir`, so that one the app did not see through
    /// is undone at the next deploy or app start (Go `settlingMarks`, `settling.go`, kept in
    /// `<data>/image_update_settling` by `app.go:304`). Each engine has a folder of its own there.
    /// Without a folder they are in memory only. Only the first call counts.
    pub fn set_settling_dir(&self, dir: std::path::PathBuf) {
        self.settling.set_root(dir);
    }

    /// The deploys that are not finished, on every engine that was asked. The recovery at app start
    /// goes by these.
    pub fn open_deploys(&self) -> Arc<OpenDeploys> {
        Arc::clone(&self.settling)
    }

    /// A session, unless `cancel` comes first: opening one asks Docker, which can hang.
    pub async fn session_until(
        &self,
        cancel: &CancellationToken,
    ) -> Result<EngineSession, ContainerError> {
        api::cancellable(cancel, self.open_engine_session()).await
    }

    /// The notes for `session`, taken once for all of its steps.
    async fn notes(
        &self,
        session: &EngineSession,
        cancel: &CancellationToken,
    ) -> Result<SessionNotes, ContainerError> {
        let settling = api::notes_on(session, &folder(session), &self.settling, cancel).await?;
        Ok(self.notes_with(session, settling))
    }

    fn notes_with(&self, session: &EngineSession, settling: OpenDeploys) -> SessionNotes {
        SessionNotes {
            settling,
            holds: self.holds.on(&folder(session)),
            warnings: Arc::clone(&self.warnings),
        }
    }

    /// Keep in `dir` which containers got the restart policy `no` from
    /// [`ContainerRuntime::settle_direct`], so that a later start of the app can give it back,
    /// and, in its folder `stops`, which ones it stopped without the fence's guard knowing.
    /// Each engine has a folder of its own there: a container that one does not list can still
    /// exist on another. Only the first call counts.
    pub fn set_holds_dir(&self, dir: &std::path::Path) {
        self.holds.untold.set_root(dir.join("stops"));
        // Not `dir` itself: the folder of [`Self::set_settling_dir`] can be the same one.
        self.holds.policy.set_root(dir.join("policy"));
    }

    /// The IDs of the containers that [`ContainerRuntime::settle_direct`] stopped without the
    /// fence's guard knowing. Read anew at each call, so it also has those of an earlier run of
    /// the app. An error when they cannot be read: any container may be one then.
    pub fn open_stops(&self) -> Result<BTreeSet<String>, String> {
        self.holds.open_stops()
    }

    /// Change how a check period polls (tests).
    pub fn with_settle_timing(mut self, timing: SettleTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Start services with their logins from a file with these programs (tests).
    pub fn with_start_programs(mut self, programs: StartPrograms) -> Self {
        self.programs = programs;
        self
    }

    /// Where Docker is now. An error: the settings of this computer name none that can be used.
    pub fn endpoint(&self) -> Result<ResolvedEndpoint, HostError> {
        match &self.endpoint {
            Some(endpoint) => Ok(endpoint.clone()),
            None => resolve_endpoint_with(&self.env),
        }
    }

    /// Whether the user named a Docker that is not the usual one of this computer.
    fn is_named_elsewhere(&self) -> bool {
        let named = self.env.get("DOCKER_HOST");
        named.is_some_and(|host| !host.trim().is_empty())
            || self.endpoint().is_ok_and(|at| at.target.is_remote())
    }

    /// The same for a session, where nothing works without it.
    fn place(&self) -> Result<ResolvedEndpoint, ContainerError> {
        self.endpoint()
            .map_err(|e| ContainerError::Unavailable(e.to_string()))
    }

    /// From now on nothing is deployed or started on an engine before [`Self::first_pass_done`]
    /// was called for it. What the first pass itself puts back is started.
    pub fn need_first_pass(&self) {
        let needed = &self.first.needed;
        needed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The engine that answers now, by the name of its folder, and whether its first pass is
    /// still to be done. A Docker that hangs is waited for only until `cancel`.
    pub async fn engine_now(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(String, bool), ContainerError> {
        let session = self.session_until(cancel).await?;
        let engine = folder(&session);
        session.close().await;
        let new = self.first_pass().as_ref() != Some(&engine);
        Ok((engine, new))
    }

    pub fn first_pass_done(&self, engine: &str) {
        *self.first_pass() = Some(engine.to_owned());
    }

    fn first_pass(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        let done = self.first.done.lock();
        done.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Refuses a deploy or a start on an engine without its first pass: there, one could run that
    /// the user stopped, or beside the previous one of a deploy that did not finish.
    pub fn may_start(&self, session: &EngineSession) -> Result<(), ContainerError> {
        let needed = &self.first.needed;
        if needed.load(std::sync::atomic::Ordering::SeqCst)
            && self.first_pass().as_ref() != Some(&folder(session))
        {
            return Err(fence::starting());
        }
        Ok(())
    }

    /// The proof that the container `id` of the service that `held` has the lock of may be
    /// started by the app itself. `None`: its last deploy is not over, that cannot be told, or it
    /// is not the service's. An error: Docker
    /// did not say.
    pub async fn settled<'h>(
        &self,
        session: &EngineSession,
        held: &'h HeldSlug,
        id: &str,
    ) -> Result<Option<Settled<'h>>, ContainerError> {
        let notes = self.notes(session, &CancellationToken::new()).await?;
        match api::settled(session, held, id, &notes.settling).await {
            Err(ContainerError::Conflict(_)) => Ok(None),
            settled => settled.map(Some),
        }
    }

    /// Open a checked single-connection [`EngineSession`].
    pub async fn open_engine_session(&self) -> Result<EngineSession, ContainerError> {
        let at = self.place()?;
        let opened =
            EngineSession::open_until(&at.target, &at.api_version, &self.env, &self.closing);
        let session = opened.await.map_err(api::map_session_err)?;
        self.wanted(session).await
    }

    /// Inspect all Desktop-managed containers into [`ContainerShape`] values (R41).
    pub async fn container_shapes(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<ContainerShape>, ContainerError> {
        check_cancel(&cancel)?;
        let session = self.session_until(&cancel).await?;
        let res = api::cancellable(&cancel, api::container_shapes(&session)).await;
        session.close().await;
        res
    }

    /// The service and the environment of each container of a deploy that is not finished. There
    /// are secrets in it: it is only for taking them out of a text.
    pub async fn environments_of_unfinished(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, BTreeMap<String, String>)>, ContainerError> {
        check_cancel(cancel)?;
        let session = self.session_until(cancel).await?;
        let known = self.settling.all();
        let read = api::environments_of_unfinished(&session, &known);
        let res = api::cancellable(cancel, read).await;
        session.close().await;
        res
    }

    /// Read daemon facts (hostname, kernel, architecture) for preflight and R42 GPU detection.
    pub async fn daemon_facts(
        &self,
        cancel: CancellationToken,
    ) -> Result<DaemonFacts, ContainerError> {
        check_cancel(&cancel)?;
        let session = self.open_engine_session().await?;
        let facts = api::get_daemon_facts(&session, &session.target().display_uri()).await;
        session.close().await;
        Ok(facts)
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), ContainerError> {
    if cancel.is_cancelled() {
        Err(ContainerError::Cancelled)
    } else {
        Ok(())
    }
}

/// Checked single-connection removal session implementing [`BoundContainerSession`].
pub struct DockerBoundSession {
    session: Arc<EngineSession>,
    notes: SessionNotes,
    /// The Docker context, when the user chose one.
    context: String,
}

impl DockerBoundSession {
    /// Which engine this is, for a command that the user types (Go `formatEngineLabel`).
    fn label(&self) -> String {
        let host = self.session.target().display_uri();
        match self.context.as_str() {
            "" => host,
            context => format!("{context} ({host})"),
        }
    }
}

impl BoundContainerSession for DockerBoundSession {
    fn session_id(&self) -> &str {
        self.session.session_id()
    }

    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
        Box::pin(async move {
            let notes = self.notes.all();
            api::plan_service_removal(&self.session, slug, critical, notes, &cancel).await
        })
    }

    fn removal_report<'a>(
        &'a self,
        names: &'a [String],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, RemovalResult> {
        Box::pin(async move {
            let present = api::volumes_present(&self.session, names);
            let present = api::cancellable(&cancel, present).await;
            let cli = api::cancellable(&cancel, async {
                Ok(api::command_line(&self.session).await.to_owned())
            });
            RemovalResult {
                checked: present.is_ok(),
                volumes_present: present.unwrap_or_default(),
                cli: cli.await.unwrap_or_default(),
                engine: self.label(),
            }
        })
    }

    fn remove<'a>(
        &'a self,
        held: &'a HeldSlug,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(&plan.slug)?;
            let notes = self.notes.all();
            api::remove_container_with_plan(&self.session, plan, instance, opts, notes, &cancel)
                .await
        })
    }

    fn not_wanted<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        note: StopNote<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async move {
            held.verify(slug)?;
            let name = container_name(slug, instance);
            let notes = self.notes.all();
            let noted = async {
                Ok(api::not_wanted_by_user(&self.session, slug, &name, note, notes).await)
            };
            Ok(api::cancellable(&cancel, noted).await?.problem)
        })
    }

    fn copies<'a>(
        &'a self,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<u32>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            api::list_copy_indices(&self.session, slug, &self.notes.settling).await
        })
    }

    fn remove_copy<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        copy_index: u32,
        stop_timeout_secs: u32,
        volumes: &'a [String],
        confirmed: Option<&'a RemovalPlan>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            api::remove_copy(
                &self.session,
                slug,
                copy_index,
                stop_timeout_secs,
                volumes,
                confirmed,
                self.notes.all(),
                &cancel,
            )
            .await
        })
    }

    fn remove_all_proxied<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        confirmed: Option<&'a RemovalPlan>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<String>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            api::remove_all_proxied_for_slug(&self.session, slug, confirmed, &cancel).await
        })
    }
}

impl ContainerRuntime for DockerEngine {
    fn start_programs(&self) -> StartPrograms {
        self.programs
    }

    fn deploy_is_open<'a>(
        &'a self,
        name: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(session) = self.open_engine_session().await else {
                return true;
            };
            let notes = self.notes(&session, &cancel).await;
            notes.map_or(true, |notes| notes.settling.pending(name))
        })
    }

    fn read_wallet_words<'a>(
        &'a self,
        slug: &'a str,
        file: WalletFile<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<WalletWords, ContainerError>> {
        Box::pin(async move {
            let read = async {
                let session = self.open_engine_session().await?;
                wallet::read_words(&session, slug, file).await
            };
            let read = cancel.run_until_cancelled(read).await;
            read.unwrap_or(Err(ContainerError::Cancelled))
        })
    }

    fn take_warnings(&self) -> Vec<String> {
        self.warnings.take()
    }

    fn container_shapes(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerShape>, ContainerError>> {
        Box::pin(DockerEngine::container_shapes(self, cancel))
    }

    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
        Box::pin(async move {
            let endpoint = self.endpoint();
            let context = endpoint.map(|e| e.context).unwrap_or_default();
            let mut found = EndpointState::Unknown;
            let asked = async {
                let at = self.place()?;
                let session = EngineSession::open(&at.target, &at.api_version, &self.env)
                    .await
                    .map_err(|e| {
                        found = host::found_at(&at.target, &e);
                        api::map_session_err(e)
                    })?;
                let session = self.wanted(session).await?;
                let version = api::get_version(&session).await;
                let info = api::get_info(&session).await;
                Ok((session, version, info))
            };
            let answer = api::cancellable(&cancel, asked).await;
            let mut status = match answer {
                Ok((session, version, info)) => {
                    let version = version.map(|v| v.version).unwrap_or_default();
                    let mut tools = BTreeMap::new();
                    tools.insert("daemon.host".to_owned(), session.target().display_uri());
                    if let Ok(info) = info {
                        if !info.architecture.is_empty() {
                            tools.insert("daemon.arch".to_owned(), info.architecture);
                        }
                        if !info.os_type.is_empty() {
                            tools.insert(
                                "daemon.os_type".to_owned(),
                                info.os_type.to_ascii_lowercase(),
                            );
                        }
                        if !info.kernel_version.is_empty() {
                            tools.insert("daemon.kernel".to_owned(), info.kernel_version);
                        }
                        if !info.name.is_empty() {
                            tools.insert("daemon.hostname".to_owned(), info.name);
                        }
                        if !info.runtimes.is_empty() {
                            let rt_list: Vec<&str> =
                                info.runtimes.keys().map(String::as_str).collect();
                            tools.insert("daemon.runtimes".to_owned(), rt_list.join(","));
                        }
                    }
                    session.close().await;
                    RuntimeStatus {
                        kind: "docker".to_owned(),
                        version,
                        context,
                        seen: Some(DockerEvidence {
                            ping_ok: true,
                            os_type: tools.get("daemon.os_type").cloned().unwrap_or_default(),
                            ..DockerEvidence::default()
                        }),
                        tools,
                        ..RuntimeStatus::default()
                    }
                }
                Err(ContainerError::Cancelled) => RuntimeStatus {
                    kind: "docker".to_owned(),
                    reason: "cancelled".to_owned(),
                    message: "Status check cancelled".to_owned(),
                    context,
                    ..RuntimeStatus::default()
                },
                Err(_) => RuntimeStatus {
                    kind: "docker".to_owned(),
                    context,
                    seen: Some(DockerEvidence {
                        endpoint: found,
                        host_set: self.is_named_elsewhere(),
                        tools: host::has_a_tool(&self.env),
                        install: host::is_installed(&self.env),
                        ..DockerEvidence::default()
                    }),
                    ..RuntimeStatus::default()
                },
            };
            if let Some(seen) = &mut status.seen {
                // As Go names the system.
                seen.goos = std::env::consts::OS.replace("macos", "darwin");
            }
            // Whoever has the user's language and knows this computer says it again.
            status.judge("en", HostHints::default());
            status
        })
    }

    fn list(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.session_until(&cancel).await?;
            let res = api::cancellable(&cancel, api::list_managed_containers(&session)).await;
            session.close().await;
            res
        })
    }

    fn deploy<'a>(
        &'a self,
        held: &'a HeldSlug,
        spec: &'a DeploySpec,
        gate: StartGate<'a>,
        progress: &'a (dyn Fn(&str) + Send + Sync),
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(&spec.slug)?;
            let session = self.session_until(&cancel).await?;
            self.may_start(&session)?;
            let notes = self.notes(&session, &cancel).await?;
            let ctx = DeployContext {
                settling: &notes.settling,
                warnings: &self.warnings,
                timing: &self.timing,
                held,
                programs: self.programs,
                gate,
                cancel: &cancel,
            };
            let res = api::deploy_container(&session, spec, progress, ctx).await;
            session.close().await;
            res
        })
    }

    fn inspect<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerDetails, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.session_until(&cancel).await?;
            let asked = api::inspect_container(&session, slug, instance);
            let res = api::cancellable(&cancel, asked).await;
            session.close().await;
            res
        })
    }

    fn stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerStats>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = api::cancellable(&cancel, self.open_engine_session()).await?;
            let read = api::fetch_container_stats(&session, &self.stats_first);
            let res = api::cancellable(&cancel, read).await;
            session.close().await;
            res
        })
    }

    fn pull<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.session_until(&cancel).await?;
            // Go ImagePull takes the caller's ctx (runtime.go:1530-1531).
            let res = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(ContainerError::Cancelled),
                res = api::pull_image(&session, image) => res,
            };
            session.close().await;
            res
        })
    }

    fn prepare_image<'a>(
        &'a self,
        spec: &'a DeploySpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.session_until(&cancel).await?;
            let res = {
                let asked = api::prepare_image(&session, spec, self.programs);
                api::cancellable(&cancel, asked).await
            };
            session.close().await;
            res
        })
    }

    fn local_image<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<LocalImage>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.session_until(&cancel).await?;
            let res = api::cancellable(&cancel, api::local_image(&session, image)).await;
            session.close().await;
            res
        })
    }

    fn local_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::local_image_digest(&session, image).await;
            session.close().await;
            res
        })
    }

    fn remote_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::remote_image_digest(&session, image).await;
            session.close().await;
            res
        })
    }

    fn events(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerEvent>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::poll_recent_events(&session).await;
            session.close().await;
            res
        })
    }

    fn create_network<'a>(
        &'a self,
        name: &'a str,
        labels: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::create_network(&session, name, labels).await;
            session.close().await;
            res
        })
    }

    fn connect_network<'a>(
        &'a self,
        network_id: &'a str,
        container_id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::connect_network(&session, network_id, container_id).await;
            session.close().await;
            res
        })
    }

    fn start<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.session_until(&cancel).await?;
            self.may_start(&session)?;
            let notes = self.notes(&session, &cancel).await?;
            // Go passes ctx into each engine call of Start (runtime.go:839-853): a cancel
            // while the session opens or the start runs sends no further request.
            let res = api::cancellable(
                &cancel,
                api::start_managed_container(&session, held, instance, gate, notes.all()),
            )
            .await;
            session.close().await;
            res
        })
    }

    fn stop<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        timeout_secs: u32,
        note: StopNote<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.open_engine_session().await?;
            let engine = folder(&session);
            let settling = api::notes_for_stop(&session, &engine, &self.settling, &cancel).await?;
            let notes = self.notes_with(&session, settling);
            // Go passes ctx into each engine call of Stop (runtime.go:794-830).
            let res = api::cancellable(
                &cancel,
                api::stop_managed_container(
                    &session,
                    slug,
                    instance,
                    timeout_secs,
                    note,
                    notes.all(),
                ),
            )
            .await;
            session.close().await;
            res
        })
    }

    fn restart<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        timeout_secs: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.session_until(&cancel).await?;
            self.may_start(&session)?;
            let notes = self.notes(&session, &cancel).await?;
            // Go passes ctx into each engine call of Restart (runtime.go:943-957).
            let res = api::cancellable(
                &cancel,
                api::restart_managed_container(
                    &session,
                    held,
                    instance,
                    gate,
                    timeout_secs,
                    notes.all(),
                ),
            )
            .await;
            session.close().await;
            res
        })
    }

    fn settle_before_start<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        gated: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<Back>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.session_until(&cancel).await?;
            self.may_start(&session)?;
            let notes = self.notes(&session, &cancel).await?;
            let notes = notes.all();
            let settle =
                api::settle_before_start(&session, held, slug, instance, gate, gated, notes);
            let res = api::cancellable(&cancel, settle).await;
            session.close().await;
            res
        })
    }

    fn recover_deploy<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        name: &'a str,
        gate: StartGate<'a>,
        gated: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Recovery, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.open_engine_session().await?;
            let notes = self.notes(&session, &cancel).await?;
            let known = notes.all().known();
            let recover = recover_set_aside(&session, held, slug, name, known, gate, gated);
            let res = api::cancellable(&cancel, recover).await;
            session.close().await;
            res
        })
    }

    fn direct_slugs(
        &self,
        all: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<DirectServices, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            if !all && self.holds.is_empty() {
                return Ok(DirectServices::default());
            }
            let session = self.session_until(&cancel).await?;
            let notes = self.notes(&session, &cancel).await?;
            let res = api::cancellable(&cancel, api::direct_slugs(&session, &notes.holds)).await;
            session.close().await;
            res
        })
    }

    fn settle_direct<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        hold: DirectHold<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DirectSettled, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            let session = self.session_until(&cancel).await?;
            let notes = self.notes(&session, &cancel).await?;
            let known = notes.all().known();
            let settle = api::settle_direct(&session, slug, hold, &notes.holds, known);
            let res = api::cancellable(&cancel, settle).await;
            session.close().await;
            res
        })
    }

    fn remove<'a>(
        &'a self,
        held: &'a HeldSlug,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(&plan.slug)?;
            let at = self.place()?;
            let (env, closing) = (&self.env, &self.closing);
            let session =
                EngineSession::open_cancellable(&at.target, &at.api_version, env, closing, &cancel)
                    .await?;
            let session = self.wanted(session).await?;
            let notes = self.notes(&session, &cancel).await?;
            let notes = notes.all();
            let res =
                api::remove_container_with_plan(&session, plan, instance, opts, notes, &cancel)
                    .await;
            session.close().await;
            res
        })
    }

    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let notes = self.notes(&session, &cancel).await?;
            let notes = notes.all();
            let res = api::plan_service_removal(&session, slug, critical, notes, &cancel).await;
            session.close().await;
            res
        })
    }

    fn logs<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::fetch_container_logs(&session, slug, instance, lines).await;
            session.close().await;
            res
        })
    }

    fn open_session(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn BoundContainerSession>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let notes = self.notes(&session, &cancel).await?;
            // The context can be another one by now, and then it says nothing about this session.
            let at = self.endpoint().ok();
            let at = at.filter(|at| at.target == *session.target());
            let bound: Box<dyn BoundContainerSession> = Box::new(DockerBoundSession {
                session: Arc::new(session.without_reconnect()),
                notes,
                context: at.map(|at| at.context).unwrap_or_default(),
            });
            Ok(bound)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use cashpilot_desktop_app::{
        FakeDirectStart, FakeLanFence, FenceNetwork, FenceStatus, FilteredNetwork, HoldStep,
        NOT_ON_NETWORK, SlugLocker, WalletReport, open_gate,
    };
    use cashpilot_desktop_app::{LABEL_ATTEMPT, OpenDeploy, Unfinished};
    use http::{Method, StatusCode};
    use http_body_util::{BodyExt, Full};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::time::Duration;

    type Change = Box<dyn FnOnce(&mut MockDaemonState) + Send>;

    /// What becomes of one request.
    #[derive(Clone, Copy, Debug)]
    enum How {
        /// Docker refuses it and does nothing.
        Refused,
        /// It never reaches Docker, and its connection ends.
        Lost,
        /// Docker does it, and its answer is lost.
        Unheard,
        /// Docker does it, and the app ends before it hears of it.
        Ends,
    }

    #[derive(Default)]
    struct MockDaemonState {
        /// What was copied to `/` of a container, by its ID.
        handed: Vec<(String, Vec<u8>)>,
        image_user: String,
        /// The answer about an image in place of a description, once it is pulled.
        image_answer: Option<(StatusCode, Value)>,
        architecture: Option<String>,
        containers: BTreeMap<String, Value>,
        volumes_deleted: Vec<String>,
        /// The volumes that a look finds. With an answer: that one is given instead.
        volumes: BTreeMap<String, Option<(u16, &'static str)>>,
        /// The containers whose unnamed volumes went with them.
        deleted_with_volumes: Vec<String>,
        networks: Vec<String>,
        networks_deleted: Vec<String>,
        network_labels: BTreeMap<String, BTreeMap<String, String>>,
        next_id: u64,
        pull_error: Option<String>,
        fail_create: bool,
        /// A create makes the container but does not say its ID.
        create_lost_reply: bool,
        /// The next answer to a request whose `METHOD path` contains this says
        /// `Connection: close`, so the daemon closes the connection after it (once).
        close_once: Option<String>,
        /// A request whose `METHOD path` contains this is carried out, then its answer is
        /// held this long: Docker did it, the reply is late.
        hold_after: Option<(String, std::time::Duration)>,
        /// `/info` gives a new ID on each read, so the engine cannot be checked by its ID.
        unstable_id: bool,
        /// The ID in `/info`, when it is not [`MOCK_ID`].
        daemon_id: Option<String>,
        /// Every new connection is closed at once, before it is read.
        refuse_connections: bool,
        /// The next container delete whose path contains this is refused, and the
        /// container stays (once).
        refuse_delete_once: Option<String>,
        /// The daemon never removes such a container.
        refuse_delete: Option<String>,
        /// What the image prints when it makes a wallet, and how that ends.
        wallet_output: String,
        wallet_exit: i64,
        /// ID of the image a pull leaves under any tag (default `sha256:img1`).
        image_id: Option<String>,
        /// A container started from this image ID exits at once.
        exits_image: Option<String>,
        /// Log text of containers made from this image ID.
        image_logs: BTreeMap<String, String>,
        images_deleted: Vec<String>,
        /// `/info` without `Runtimes`, or with these.
        runtimes: Option<Vec<String>>,
        /// Files in the one data volume, by path in the container.
        files: BTreeMap<String, Vec<u8>>,
        /// The mode and the owner of a file in `files`. One without is a new wallet file.
        owners: BTreeMap<String, wallet::FileOwner>,
        /// Archive writes refused.
        fail_archive_put: bool,
        /// Creating a container of exactly this name fails.
        fail_create_named: Option<String>,
        /// The build Docker records at create time, when another pull moved the tag.
        create_image_id: Option<String>,
        /// The daemon's message for a refused create, or start.
        create_error: Option<String>,
        start_error: Option<String>,
        /// A pull is held this long before its answer.
        pull_hold: Option<std::time::Duration>,
        pulls_started: usize,
        /// Named volumes every container mounts besides `vol-data`.
        extra_mounts: Vec<String>,
        /// Volume deletes the daemon refuses.
        refuse_volumes: Vec<String>,
        /// A request whose `METHOD path` contains this is held this long before its answer.
        hold: Option<(String, std::time::Duration)>,
        /// Every request as `METHOD path`, in arrival order.
        requests: Vec<String>,
        /// The next stop happens, then its connection is dropped without an answer (once).
        stop_cut_once: bool,
        /// After the next stop, every container is inspected without its State (once).
        stop_hides_state_once: bool,
        /// The next rename happens, then its connection is dropped without an answer (once).
        rename_cut_once: bool,
        /// The next create happens, then its connection is dropped without an answer (once).
        create_cut_once: bool,
        /// The next start happens, then its connection is dropped without an answer (once).
        start_cut_once: bool,
        /// The next create puts this container under the name instead of the one asked for
        /// and answers 409 (once), or with `create_lost_reply` without an ID.
        create_makes: Option<Value>,
        /// The next log read is held this long before its answer (once).
        logs_hold_once: Option<std::time::Duration>,
        /// The next log read drops the connection without an answer (once).
        logs_drop_once: bool,
        /// Every archive read answers these bytes.
        raw_archive: Option<Vec<u8>>,
        /// When a request whose `METHOD path` contains this arrives, this computer stops
        /// allowing direct starts.
        refuse_from: Option<(String, Arc<FakeDirectStart>)>,
        /// The same, but it starts allowing them.
        allow_from: Option<(String, Arc<FakeDirectStart>)>,
        /// What changes when the next request whose `METHOD path` contains this arrives (once).
        once: Option<(String, Change)>,
        /// The request after this many others: what changes when it arrives, what becomes of
        /// it, and who hears that the app ends (once).
        fault: Option<(usize, Change, Option<How>, Arc<tokio::sync::Notify>)>,
        /// The next `fault`, counted from the request after the first one.
        second: Option<(usize, How, Change)>,
        /// From this request on, no container may start.
        no_start_from: Option<usize>,
        /// The most copies that ran at the same time. One with an ID `other…` is not a copy.
        most_running: usize,
        /// A start or restart was sent for one copy, and another one ran after it as well.
        started_beside: bool,
        /// A request removed the only copy.
        deleted_last: bool,
        /// A request stopped, started, renamed or removed a container that is not a copy.
        touched_other: bool,
        /// A request changed a container that it named, not by its ID.
        by_name: bool,
        /// The next change of a restart policy is answered as done, and does nothing (once).
        update_ignored_once: bool,
        /// The next request whose `METHOD path` contains this is refused, and nothing
        /// happens (once).
        refuse_once: Option<String>,
        /// The next request whose `METHOD path` contains this never reaches Docker, and its
        /// connection ends (once).
        lose_once: Option<String>,
        /// The wallet file was written after a stop was sent, and while a copy ran.
        wallet_under_a_copy: bool,
        /// Like `refuse_from`, from the first request after `close_once` closed the connection.
        refuse_once_closed: Option<Arc<FakeDirectStart>>,
        /// What changes when `close_once` closed the connection.
        once_closed: Option<fn(&mut MockDaemonState)>,
        /// The daemon's message for a start or restart it answers with 404.
        start_missing: Option<String>,
        /// The daemon's status and message for a stop.
        stop_fails: Option<(u16, String)>,
        /// The labels that the pulled image has.
        image_labels: Option<BTreeMap<String, String>>,
        /// Each network connect: the network in the path, and the body.
        connects: Vec<(String, Value)>,
        /// The next answer to a GET whose path contains this is over the 32 MiB limit (once).
        huge_once: Option<String>,
    }

    /// The last start of a container that the mock did not start itself.
    const STARTED: &str = "before the deploy";

    fn mock_image_id(g: &MockDaemonState) -> String {
        g.image_id
            .clone()
            .unwrap_or_else(|| "sha256:img1".to_owned())
    }

    const MOCK_ID: &str = "MOCK-DAEMON-1";

    fn folder_of(engine: &DockerEngine, daemon_id: &str) -> String {
        host::engine_folder(daemon_id, &engine.endpoint().unwrap().target)
    }

    /// The folder of the engine that was asked last.
    fn endpoint_key(engine: &DockerEngine) -> String {
        engine.settling.engine().name().unwrap()
    }

    async fn start_mock_daemon() -> (
        DockerEngine,
        Arc<Mutex<MockDaemonState>>,
        tokio::task::JoinHandle<()>,
    ) {
        let state = Arc::new(Mutex::new(MockDaemonState::default()));
        let state_srv = Arc::clone(&state);
        let mut listener = memory_net::MemoryListener::bind();
        let host = listener.host().to_owned();

        let handle = tokio::spawn(async move {
            loop {
                let stream = listener.accept().await;
                if state_srv.lock().unwrap().refuse_connections {
                    drop(stream);
                    continue;
                }
                let st = Arc::clone(&state_srv);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let st = Arc::clone(&st);
                                async move {
                                    let method = req.method().clone();
                                    let path = req.uri().path().to_owned();
                                    let query = req.uri().query().unwrap_or("").to_owned();
                                    let body_bytes =
                                        req.into_body().collect().await.unwrap().to_bytes();
                                    let line = format!("{method} {path}");
                                    let mut fault = None;
                                    let before;
                                    let held = {
                                        let mut g = st.lock().unwrap();
                                        g.requests.push(line.clone());
                                        if let Some((_, change)) =
                                            g.once.take_if(|(pat, _)| line.contains(pat.as_str()))
                                        {
                                            change(&mut g);
                                        }
                                        let due = g.fault.take_if(|(n, ..)| *n == 0);
                                        if let Some((n, ..)) = &mut g.fault {
                                            *n -= 1;
                                        }
                                        if let Some((_, change, what, ended)) = due {
                                            change(&mut g);
                                            if let Some((at, how, change)) = g.second.take() {
                                                let same = Arc::clone(&ended);
                                                g.fault = Some((at, change, Some(how), same));
                                            }
                                            fault = what.map(|what| (what, ended));
                                        }
                                        if matches!(fault, Some((How::Lost, _))) {
                                            return Err(std::io::Error::other("lost"));
                                        }
                                        if matches!(fault, Some((How::Refused, _))) {
                                            return Ok(json_resp(
                                                StatusCode::INTERNAL_SERVER_ERROR,
                                                json!({"message": "refused"}),
                                            ));
                                        }
                                        g.touched_other |= method != Method::GET
                                            && path.contains("/containers/other");
                                        g.by_name |= method != Method::GET
                                            && path.contains("/containers/cashpilot-");
                                        before = copies(&g).count();
                                        if let Some((pat, direct)) = &g.refuse_from
                                            && line.contains(pat.as_str())
                                        {
                                            direct.refuse("proxied_only");
                                        }
                                        if let Some((pat, direct)) = &g.allow_from
                                            && line.contains(pat.as_str())
                                        {
                                            direct.allow();
                                        }
                                        if g.refuse_once
                                            .as_deref()
                                            .is_some_and(|p| line.contains(p))
                                        {
                                            g.refuse_once = None;
                                            return Ok(json_resp(
                                                StatusCode::INTERNAL_SERVER_ERROR,
                                                json!({"message": "refused once"}),
                                            ));
                                        }
                                        if g.lose_once
                                            .take_if(|p| line.contains(p.as_str()))
                                            .is_some()
                                        {
                                            return Err(std::io::Error::other("lost"));
                                        }
                                        g.wallet_under_a_copy |= method == Method::PUT
                                            && copies(&g).any(is_up)
                                            && g.requests.iter().any(|r| r.ends_with("/stop"));
                                        g.hold
                                            .clone()
                                            .filter(|(pat, _)| line.contains(pat.as_str()))
                                    };
                                    if let Some((_, hold)) = held {
                                        tokio::time::sleep(hold).await;
                                    }
                                    if path.ends_with("/images/create") {
                                        let hold = {
                                            let mut g = st.lock().unwrap();
                                            g.pulls_started += 1;
                                            g.pull_hold
                                        };
                                        if let Some(hold) = hold {
                                            tokio::time::sleep(hold).await;
                                        }
                                    }
                                    if path.ends_with("/logs") {
                                        let (hold, drop_it) = {
                                            let mut g = st.lock().unwrap();
                                            let drop_it = std::mem::take(&mut g.logs_drop_once);
                                            (g.logs_hold_once.take(), drop_it)
                                        };
                                        if let Some(hold) = hold {
                                            tokio::time::sleep(hold).await;
                                        }
                                        if drop_it {
                                            // A service error closes the connection
                                            // with no answer, as a daemon reset would.
                                            return Err(std::io::Error::other("dropped"));
                                        }
                                    }

                                    let mut resp =
                                        handle_mock(&st, method, &path, &query, &body_bytes);
                                    watch(&mut st.lock().unwrap(), &line, before);
                                    match fault {
                                        Some((How::Ends, ended)) => {
                                            ended.notify_one();
                                            std::future::pending::<()>().await;
                                        }
                                        Some(_) => return Err(std::io::Error::other("cut off")),
                                        None => {}
                                    }
                                    let held_after = st
                                        .lock()
                                        .unwrap()
                                        .hold_after
                                        .clone()
                                        .filter(|(pat, _)| line.contains(pat.as_str()));
                                    if let Some((_, hold)) = held_after {
                                        tokio::time::sleep(hold).await;
                                    }
                                    let cut = {
                                        let mut g = st.lock().unwrap();
                                        if g.huge_once.as_deref().is_some_and(|p| line.contains(p))
                                        {
                                            g.huge_once = None;
                                            *resp.body_mut() =
                                                Full::new(Bytes::from(vec![b' '; (32 << 20) + 1]));
                                        }
                                        if g.close_once.as_deref().is_some_and(|p| line.contains(p))
                                        {
                                            g.close_once = None;
                                            if let Some(change) = g.once_closed.take() {
                                                change(&mut g);
                                            }
                                            if let Some(direct) = g.refuse_once_closed.take() {
                                                g.refuse_from = Some((String::new(), direct));
                                            }
                                            resp.headers_mut().insert(
                                                hyper::header::CONNECTION,
                                                hyper::header::HeaderValue::from_static("close"),
                                            );
                                        }
                                        if path.ends_with("/stop")
                                            && std::mem::take(&mut g.stop_hides_state_once)
                                        {
                                            for c in g.containers.values_mut() {
                                                c["NoState"] = json!(true);
                                            }
                                        }
                                        (path.ends_with("/stop")
                                            && std::mem::take(&mut g.stop_cut_once))
                                            || (path.ends_with("/rename")
                                                && std::mem::take(&mut g.rename_cut_once))
                                            || (path.ends_with("/containers/create")
                                                && std::mem::take(&mut g.create_cut_once))
                                            || (path.ends_with("/start")
                                                && std::mem::take(&mut g.start_cut_once))
                                    };
                                    if cut {
                                        return Err(std::io::Error::other("cut off"));
                                    }
                                    Ok::<_, std::io::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let endpoint = ResolvedEndpoint {
            target: EndpointTarget::Tcp {
                host: host.clone(),
                port: 2375,
                base_path: String::new(),
                tls: None,
            },
            context: "test-ctx".to_owned(),
            api_version: "1.45".to_owned(),
            named: true,
            given: format!("tcp://{host}:2375"),
        };
        let engine = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        // Most tests write a note before they ask it for something.
        engine.settling.engine().asked(&folder_of(&engine, MOCK_ID));
        (engine, state, handle)
    }

    /// The containers of the mock that are copies of the service.
    fn copies(g: &MockDaemonState) -> impl Iterator<Item = &Value> {
        g.containers.values().filter(|c| {
            let is = |key: &str, what: &str| c[key].as_str().is_some_and(|v| v.contains(what));
            !is("Id", "other") && !is("Name", "-wallet")
        })
    }

    /// Whether it has a process.
    fn is_up(c: &Value) -> bool {
        ["running", "restarting", "paused"].contains(&c["Status"].as_str().unwrap())
    }

    /// Note what the request `line` did to the containers, of which `before` were copies.
    fn watch(g: &mut MockDaemonState, line: &str, before: usize) {
        let up = copies(g).filter(|c| is_up(c)).count();
        g.most_running = g.most_running.max(up);
        g.started_beside |= (line.ends_with("/start") || line.ends_with("/restart")) && up > 1;
        g.deleted_last |= line.starts_with("DELETE") && before > 0 && copies(g).count() == 0;
    }

    fn json_resp(status: StatusCode, val: Value) -> hyper::Response<Full<Bytes>> {
        hyper::Response::builder()
            .status(status)
            .header("Content-Type", "application/json")
            .body(Full::new(Bytes::from(serde_json::to_vec(&val).unwrap())))
            .unwrap()
    }

    fn handle_mock(
        st: &Arc<Mutex<MockDaemonState>>,
        method: Method,
        path: &str,
        query: &str,
        body: &[u8],
    ) -> hyper::Response<Full<Bytes>> {
        let stripped = path.strip_prefix("/v1.45").unwrap_or(path);
        match (method, stripped) {
            (Method::GET, "/_ping") => hyper::Response::builder()
                .status(StatusCode::OK)
                .header("API-Version", "1.45")
                .body(Full::new(Bytes::from_static(b"OK")))
                .unwrap(),
            (Method::GET, "/info") => {
                let g = st.lock().unwrap();
                let id = if g.unstable_id {
                    format!("MOCK-{}", g.requests.len())
                } else {
                    g.daemon_id.clone().unwrap_or_else(|| MOCK_ID.to_owned())
                };
                drop(g);
                let mut info = json!({
                    "ID": id,
                    "Name": "mock-host",
                    "Architecture": "x86_64",
                    "OSType": "linux"
                });
                if let Some(machine) = &st.lock().unwrap().architecture {
                    info["Architecture"] = json!(machine);
                }
                if let Some(rts) = &st.lock().unwrap().runtimes {
                    let map: serde_json::Map<String, Value> =
                        rts.iter().map(|r| (r.clone(), json!({}))).collect();
                    info["Runtimes"] = Value::Object(map);
                }
                json_resp(StatusCode::OK, info)
            }
            (Method::GET, "/version") => json_resp(
                StatusCode::OK,
                json!({"Version": "27.3.1", "ApiVersion": "1.45"}),
            ),
            (Method::POST, "/images/create") => {
                if let Some(err) = st.lock().unwrap().pull_error.clone() {
                    json_resp(StatusCode::OK, json!({"error": err}))
                } else {
                    json_resp(StatusCode::OK, json!({"status": "ok"}))
                }
            }
            (Method::GET, p)
                if p.starts_with("/images/")
                    && p.ends_with("/json")
                    && st.lock().unwrap().image_answer.is_some() =>
            {
                let (status, body) = st.lock().unwrap().image_answer.clone().unwrap();
                json_resp(status, body)
            }
            (Method::GET, p) if p.starts_with("/images/") && p.ends_with("/json") => json_resp(
                StatusCode::OK,
                json!({
                    "Id": mock_image_id(&st.lock().unwrap()),
                    "RepoDigests": ["repo@sha256:localdigest"],
                    "Created": "2026-12-20T00:00:00Z",
                    "Config": {
                        "Entrypoint": ["/app/run"],
                        "Cmd": [],
                        "User": st.lock().unwrap().image_user,
                        "Labels": st.lock().unwrap().image_labels
                    }
                }),
            ),
            (Method::DELETE, p) if p.starts_with("/images/") => {
                let img = p.trim_start_matches("/images/").replace("%3A", ":");
                st.lock().unwrap().images_deleted.push(img);
                json_resp(StatusCode::OK, json!([]))
            }
            (Method::GET, p) if p.starts_with("/distribution/") && p.ends_with("/json") => {
                json_resp(
                    StatusCode::OK,
                    json!({"Descriptor": {"digest": "sha256:remotedigest"}}),
                )
            }
            (Method::POST, "/containers/create") => {
                let mut g = st.lock().unwrap();
                let named = query.strip_prefix("name=").unwrap_or("");
                if let Some(holder) = g.create_makes.take() {
                    g.containers.insert(named.to_owned(), holder);
                    if g.create_lost_reply {
                        return json_resp(StatusCode::CREATED, json!({}));
                    }
                    return json_resp(
                        StatusCode::CONFLICT,
                        json!({"message": "name is already in use"}),
                    );
                }
                if g.containers.contains_key(named) {
                    return json_resp(
                        StatusCode::CONFLICT,
                        json!({"message": "name is already in use"}),
                    );
                }
                if let Some(message) = g.create_error.clone() {
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({ "message": message }),
                    );
                }
                if g.fail_create || g.fail_create_named.as_deref() == Some(named) {
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"message": "injected create failure"}),
                    );
                }
                g.next_id += 1;
                let id = format!("cid-{:04}", g.next_id);
                let name = query.strip_prefix("name=").unwrap_or("unnamed").to_owned();
                let mut payload: Value = serde_json::from_slice(body).unwrap_or(json!({}));
                payload["Id"] = json!(id.clone());
                payload["Name"] = json!(format!("/{name}"));
                payload["Status"] = json!("created");
                payload["ImageId"] = json!(
                    g.create_image_id
                        .clone()
                        .unwrap_or_else(|| mock_image_id(&g))
                );
                g.containers.insert(name, payload);
                if g.create_lost_reply {
                    return json_resp(StatusCode::CREATED, json!({}));
                }
                json_resp(StatusCode::CREATED, json!({"Id": id}))
            }
            (Method::POST, p) if p.starts_with("/containers/") && p.ends_with("/rename") => {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/rename");
                let new_name = query.strip_prefix("name=").unwrap_or("renamed").to_owned();
                let mut g = st.lock().unwrap();
                let key = g
                    .containers
                    .iter()
                    .find(|(n, c)| n.as_str() == target || c["Id"] == target)
                    .map(|(n, _)| n.clone());
                if let Some(old_key) = key {
                    // Docker refuses a name another container holds.
                    if old_key != new_name && g.containers.contains_key(&new_name) {
                        return json_resp(
                            StatusCode::CONFLICT,
                            json!({"message": "name is already in use"}),
                        );
                    }
                    let mut val = g.containers.remove(&old_key).unwrap();
                    val["Name"] = json!(format!("/{new_name}"));
                    g.containers.insert(new_name, val);
                    hyper::Response::builder()
                        .status(StatusCode::NO_CONTENT)
                        .body(Full::new(Bytes::new()))
                        .unwrap()
                } else {
                    json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
                }
            }
            (Method::GET, "/containers/json") => {
                let g = st.lock().unwrap();
                let items: Vec<Value> = g
                    .containers
                    .iter()
                    .filter(|(_, c)| c["Unlisted"] != json!(true))
                    .map(|(name, c)| {
                        // One with a `Blank` is listed without that.
                        let blank = |what: &str| c["Blank"] == json!(what);
                        // One with a `Link` has the name that a link gives it first.
                        let link = c["Link"].as_str().map(str::to_owned);
                        let names: Vec<_> = link.into_iter().chain([format!("/{name}")]).collect();
                        json!({
                            "Id": if blank("ID") { json!("") } else { c["Id"].clone() },
                            "Names": if blank("name") { &names[..0] } else { &names[..] },
                            "Image": c["Image"],
                            "State": c["Status"],
                            "Labels": c["Labels"],
                        })
                    })
                    .collect();
                json_resp(StatusCode::OK, Value::Array(items))
            }
            (Method::GET, p) if p.starts_with("/containers/") && p.ends_with("/json") => {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/json");
                let g = st.lock().unwrap();
                let found = g
                    .containers
                    .get(target)
                    .or_else(|| g.containers.values().find(|c| c["Id"] == target));
                if let Some(c) = found {
                    let mut mounts = vec![json!(
                        {"Type": "volume", "Name": "vol-data", "Destination": "/data", "RW": true}
                    )];
                    for v in &g.extra_mounts {
                        mounts.push(json!(
                            {"Type": "volume", "Name": v, "Destination": format!("/{v}"), "RW": true}
                        ));
                    }
                    // One with `Mounts` has these and no other.
                    if let Some(own) = c["Mounts"].as_array() {
                        mounts = own.clone();
                    }
                    let mut inspect = json!({
                        "Id": c["Id"],
                        "Name": c["Name"],
                        "Image": c["ImageId"].as_str().unwrap_or("sha256:img1"),
                        "State": {
                            "Status": c["Status"],
                            "Running": c["Status"] == "running"
                                || c["Status"] == "paused" && c["StatusOnly"] != true,
                            "Error": c["StateError"].as_str().unwrap_or(""),
                            "StartedAt": c["StartedAt"].as_str().unwrap_or(STARTED),
                            "RestartCount": c["RestartCount"].as_i64().unwrap_or(0)
                        },
                        "Config": {
                            "Image": c["Image"],
                            "Env": c["Env"],
                            "Entrypoint": c["Entrypoint"],
                            "Cmd": c["Cmd"],
                            "Labels": c["Labels"]
                        },
                        "HostConfig": c["HostConfig"],
                        "NetworkSettings": {"Networks": {"bridge": {}}},
                        "Mounts": mounts
                    });
                    // Docker shows the endpoint a container was created or connected with.
                    for on in [&c["NetworkingConfig"]["EndpointsConfig"], &c["Networks"]] {
                        if on.is_object() {
                            inspect["NetworkSettings"]["Networks"] = on.clone();
                        }
                    }
                    if c["NoRunning"] == json!(true) {
                        inspect["State"].as_object_mut().unwrap().remove("Running");
                    }
                    // A container marked `NoState` is inspected without its State.
                    if c["NoState"] == json!(true) {
                        inspect.as_object_mut().unwrap().remove("State");
                    }
                    json_resp(StatusCode::OK, inspect)
                } else {
                    json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
                }
            }
            (Method::POST, p)
                if p.starts_with("/containers/")
                    && (p.ends_with("/start") || p.ends_with("/restart")) =>
            {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/start")
                    .trim_end_matches("/restart");
                let mut g = st.lock().unwrap();
                if let Some(message) = g.start_missing.clone() {
                    return json_resp(StatusCode::NOT_FOUND, json!({ "message": message }));
                }
                if let Some(message) = g.start_error.clone() {
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({ "message": message }),
                    );
                }
                let exits = g.exits_image.clone();
                let now = format!("request {}", g.requests.len());
                for (name, c) in g.containers.iter_mut() {
                    if name == target || c["Id"] == target {
                        let gone = exits.is_some() && c["ImageId"].as_str() == exits.as_deref();
                        c["Status"] = json!(if gone { "exited" } else { "running" });
                        c["StartedAt"] = json!(now);
                        c["StoppedByHand"] = json!(false);
                        return hyper::Response::builder()
                            .status(StatusCode::NO_CONTENT)
                            .body(Full::new(Bytes::new()))
                            .unwrap();
                    }
                }
                json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
            }
            (Method::POST, p) if p.starts_with("/containers/") && p.ends_with("/wait") => {
                let g = st.lock().unwrap();
                json_resp(StatusCode::OK, json!({ "StatusCode": g.wallet_exit }))
            }
            (Method::POST, p) if p.starts_with("/containers/") && p.ends_with("/stop") => {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/stop");
                let mut g = st.lock().unwrap();
                if let Some((status, message)) = g.stop_fails.clone() {
                    let status = StatusCode::from_u16(status).unwrap();
                    return json_resp(status, json!({ "message": message }));
                }
                for (name, c) in g.containers.iter_mut() {
                    if name == target || c["Id"] == target {
                        // Docker keeps in mind that somebody stopped a container that was up.
                        if c["Status"] != "exited" && c["Status"] != "created" {
                            c["StoppedByHand"] = json!(true);
                        }
                        // One that never ran stays one that never ran.
                        if c["Status"] != "created" {
                            c["Status"] = json!("exited");
                        }
                        return hyper::Response::builder()
                            .status(StatusCode::NO_CONTENT)
                            .body(Full::new(Bytes::new()))
                            .unwrap();
                    }
                }
                json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
            }
            (Method::POST, p) if p.starts_with("/containers/") && p.ends_with("/update") => {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/update");
                let mut g = st.lock().unwrap();
                if std::mem::take(&mut g.update_ignored_once) {
                    return json_resp(StatusCode::OK, json!({"Warnings": []}));
                }
                let Some(c) = g.containers.values_mut().find(|c| c["Id"] == target) else {
                    return json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}));
                };
                let change: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(change.as_object().unwrap().len(), 1, "{change}");
                c["HostConfig"]["RestartPolicy"] = change["RestartPolicy"].clone();
                json_resp(StatusCode::OK, json!({"Warnings": []}))
            }
            (Method::GET, p) if p.starts_with("/containers/") && p.ends_with("/archive") => {
                let path = query
                    .strip_prefix("path=")
                    .unwrap_or("")
                    .replace("%2F", "/");
                let g = st.lock().unwrap();
                if let Some(raw) = g.raw_archive.clone() {
                    return hyper::Response::builder()
                        .status(StatusCode::OK)
                        .body(Full::new(Bytes::from(raw)))
                        .unwrap();
                }
                match g.files.get(&path) {
                    Some(content) => {
                        let name = path.rsplit('/').next().unwrap_or("");
                        hyper::Response::builder()
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from(wallet::file_tar(
                                name,
                                content,
                                g.owners.get(&path).copied().unwrap_or_default(),
                            ))))
                            .unwrap()
                    }
                    None => json_resp(StatusCode::NOT_FOUND, json!({"message": "no such file"})),
                }
            }
            (Method::PUT, p) if p.starts_with("/containers/") && p.ends_with("/archive") => {
                let folder = query
                    .strip_prefix("path=")
                    .unwrap_or("")
                    .replace("%2F", "/");
                let mut g = st.lock().unwrap();
                if g.fail_archive_put {
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"message": "injected archive failure"}),
                    );
                }
                if folder == "/" {
                    let id = p.trim_start_matches("/containers/");
                    let id = id.trim_end_matches("/archive").to_owned();
                    g.handed.push((id, body.to_vec()));
                    return json_resp(StatusCode::OK, json!({}));
                }
                // One file per archive: its header names it.
                let name_end = body[..100].iter().position(|&b| b == 0).unwrap_or(100);
                let name = String::from_utf8_lossy(&body[..name_end]).to_string();
                let (content, owner) = wallet::first_file(body)
                    .unwrap()
                    .map(|file| (file.content, file.owner))
                    .unwrap_or_default();
                let path = format!("{folder}/{name}");
                g.owners.insert(path.clone(), owner);
                g.files.insert(path, content);
                json_resp(StatusCode::OK, json!({}))
            }
            (Method::GET, p) if p.starts_with("/containers/") && p.ends_with("/logs") => {
                let target = p
                    .trim_start_matches("/containers/")
                    .trim_end_matches("/logs");
                let g = st.lock().unwrap();
                let text = g
                    .containers
                    .iter()
                    .find(|(n, c)| n.as_str() == target || c["Id"] == target)
                    .and_then(|(_, c)| c["ImageId"].as_str())
                    .and_then(|img| g.image_logs.get(img).cloned())
                    .unwrap_or_else(|| "started!\n".to_owned());
                let c = g.containers.values().find(|c| c["Id"] == target);
                let makes = |c: &Value| c["Labels"][LABEL_WALLET_HELPER] == "generate";
                let text = if c.is_some_and(makes) {
                    g.wallet_output.clone()
                } else {
                    text
                };
                let mut frame = Vec::new();
                frame.extend_from_slice(&[1, 0, 0, 0]);
                frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
                frame.extend_from_slice(text.as_bytes());
                hyper::Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from(frame)))
                    .unwrap()
            }
            (Method::DELETE, p) if p.starts_with("/containers/") => {
                let target = p.trim_start_matches("/containers/");
                let mut g = st.lock().unwrap();
                let c = g.containers.values().find(|c| c["Id"] == target);
                let of = c.and_then(|c| c["Name"].as_str()).unwrap_or_default();
                let stays = g.refuse_delete.as_deref();
                if stays.is_some_and(|pat| of.contains(pat)) {
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"message": "it stays"}),
                    );
                }
                if g.refuse_delete_once
                    .as_deref()
                    .is_some_and(|pat| p.contains(pat))
                {
                    g.refuse_delete_once = None;
                    return json_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"message": "injected removal failure"}),
                    );
                }
                let is = |(name, c): (&String, &Value)| *name == target || c["Id"] == target;
                let Some((name, up)) = g
                    .containers
                    .iter()
                    .find(|(n, c)| is((n, c)))
                    .map(|(n, c)| (n.clone(), is_up(c)))
                else {
                    let message = format!("No such container: {target}");
                    return json_resp(StatusCode::NOT_FOUND, json!({ "message": message }));
                };
                if up && !query.contains("force=1") {
                    let message = "container is running: stop the container before removing";
                    return json_resp(StatusCode::CONFLICT, json!({ "message": message }));
                }
                if query.contains("v=1") {
                    g.deleted_with_volumes.push(target.to_owned());
                }
                g.containers.remove(&name);
                hyper::Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap()
            }
            (Method::GET, p) if p.starts_with("/volumes/") => {
                let vol = p.trim_start_matches("/volumes/");
                match st.lock().unwrap().volumes.get(vol) {
                    Some(None) => json_resp(StatusCode::OK, json!({ "Name": vol })),
                    Some(Some((status, says))) => {
                        let status = StatusCode::from_u16(*status).unwrap();
                        json_resp(status, json!({ "message": says }))
                    }
                    None => {
                        let says = format!("get {vol}: no such volume");
                        json_resp(StatusCode::NOT_FOUND, json!({ "message": says }))
                    }
                }
            }
            (Method::DELETE, p) if p.starts_with("/volumes/") => {
                let vol = p.trim_start_matches("/volumes/").to_owned();
                let mut g = st.lock().unwrap();
                if g.refuse_volumes.contains(&vol) {
                    return json_resp(StatusCode::CONFLICT, json!({"message": "volume is in use"}));
                }
                if let Some(Some((status, says))) = g.volumes.get(&vol) {
                    let status = StatusCode::from_u16(*status).unwrap();
                    return json_resp(status, json!({ "message": says }));
                }
                g.volumes_deleted.push(vol);
                hyper::Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap()
            }
            (Method::POST, "/networks/create") => {
                let val: Value = serde_json::from_slice(body).unwrap_or(json!({}));
                if let Some(n) = val["Name"].as_str() {
                    st.lock().unwrap().networks.push(n.to_owned());
                }
                json_resp(StatusCode::CREATED, json!({"Id": "net-1"}))
            }
            (Method::POST, p) if p.starts_with("/networks/") && p.ends_with("/connect") => {
                let network = p.trim_start_matches("/networks/");
                let network = network.trim_end_matches("/connect").to_owned();
                let body = serde_json::from_slice(body).unwrap();
                st.lock().unwrap().connects.push((network, body));
                json_resp(StatusCode::OK, json!({}))
            }
            (Method::GET, p) if p.starts_with("/networks/") => {
                let name = p.trim_start_matches("/networks/");
                let g = st.lock().unwrap();
                let Some(labels) = g.network_labels.get(name) else {
                    return json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}));
                };
                json_resp(
                    StatusCode::OK,
                    json!({"Id": format!("network-{name}"), "Name": name, "Labels": labels}),
                )
            }
            (Method::DELETE, p) if p.starts_with("/networks/") => {
                st.lock()
                    .unwrap()
                    .networks_deleted
                    .push(p.trim_start_matches("/networks/").to_owned());
                hyper::Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap()
            }
            _ => json_resp(StatusCode::NOT_FOUND, json!({"message": "unhandled"})),
        }
    }

    /// What dialling the socket of this computer says is told apart, and a Docker that takes the
    /// connection and says nothing is never one that is not installed.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_state_of_the_socket_says_why_docker_does_not_answer() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        // A short path: that of a socket may not be long.
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let reason = async |socket: &str, vars: &[(&str, &str)], places: &[&std::path::Path]| {
            let path = dir.path().join(socket);
            let env = ResolveEnv {
                vars: vars
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                known_places: places.iter().map(|place| place.to_path_buf()).collect(),
                ..ResolveEnv::default()
            };
            let at = ResolvedEndpoint {
                given: format!("unix://{}", path.display()),
                target: EndpointTarget::Unix { path },
                context: String::new(),
                api_version: String::new(),
                named: false,
            };
            let status = DockerEngine::with_endpoint(at, env);
            let status = status.status(CancellationToken::new()).await;
            assert!(!status.available, "{socket}: {status:?}");
            assert_ne!(status.message, "", "{socket}");
            status.reason
        };

        let app = dir.path().join("Docker.app");
        std::fs::create_dir(&app).unwrap();
        let (nowhere, installed) = ([&*dir.path().join("no.app")], [&*app]);
        assert_eq!(reason("absent", &[], &nowhere).await, "not-installed");
        assert_eq!(reason("absent", &[], &installed).await, "not-running");
        let tools = dir.path().join("tools");
        std::fs::create_dir(&tools).unwrap();
        std::fs::write(tools.join("podman"), "").unwrap();
        let with_tools = [("PATH", tools.to_str().unwrap())];
        assert_eq!(reason("absent", &with_tools, &nowhere).await, "unreachable");
        assert_eq!(
            reason("absent", &with_tools, &installed).await,
            "not-running"
        );
        let named = [("DOCKER_HOST", "unix:///named")];
        assert_eq!(reason("absent", &named, &[]).await, "unreachable");

        drop(UnixListener::bind(dir.path().join("refused")).unwrap());
        assert_eq!(reason("refused", &[], &[]).await, "not-running");

        let denied = dir.path().join("denied");
        let _of_another = UnixListener::bind(&denied).unwrap();
        std::fs::set_permissions(&denied, PermissionsExt::from_mode(0o000)).unwrap();
        // The administrator may open everything.
        if std::os::unix::net::UnixStream::connect(&denied).is_err() {
            assert_eq!(reason("denied", &[], &[]).await, "access-denied");
        }

        let quiet = UnixListener::bind(dir.path().join("quiet")).unwrap();
        std::thread::spawn(move || {
            for _ in 0..2 {
                drop(quiet.accept().unwrap());
            }
        });
        assert_eq!(reason("quiet", &[], &nowhere).await, "unreachable");
        assert_eq!(reason("quiet", &[], &installed).await, "not-running");
    }

    #[tokio::test]
    async fn full_lifecycle_and_critical_volume_guard_against_mock_daemon() {
        let (engine, state, handle) = start_mock_daemon().await;
        let cancel = CancellationToken::new();

        let status = engine.status(cancel.clone()).await;
        assert!(status.available);
        assert_eq!(status.version, "27.3.1");

        let locker = SlugLocker::new();
        let (held, _guard) = locker.try_lock("pawns").unwrap();

        let mut spec = DeploySpec::default();
        spec.slug = "pawns".to_owned();
        spec.image = "iproyal/pawns-cli:latest".to_owned();
        spec.instance = 1;

        let info = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
            .await
            .unwrap();
        assert_eq!(info.status, "running");
        assert_eq!(info.name, "cashpilot-pawns");

        // Verify NVIDIA_VISIBLE_DEVICES=void was stamped on non-GPU container
        let details = engine.inspect("pawns", 1, cancel.clone()).await.unwrap();
        assert!(
            details
                .env_keys
                .contains(&NVIDIA_VISIBLE_DEVICES.to_owned())
        );

        // Logs demux
        let logs = engine.logs("pawns", 1, 50, cancel.clone()).await.unwrap();
        assert_eq!(logs, "started!\n");
        {
            // Read by the ID that was checked, never by the name.
            let g = state.lock().unwrap();
            let id = g.containers["cashpilot-pawns"]["Id"].as_str().unwrap();
            let read = g.requests.iter().rfind(|r| r.ends_with("/logs")).unwrap();
            assert!(read.ends_with(&format!("/containers/{id}/logs")), "{read}");
        }

        // Digests
        assert_eq!(
            engine
                .local_digest("iproyal/pawns-cli:latest", cancel.clone())
                .await
                .unwrap()
                .as_deref(),
            Some("sha256:localdigest")
        );
        assert_eq!(
            engine
                .remote_digest("iproyal/pawns-cli:latest", cancel.clone())
                .await
                .unwrap()
                .as_deref(),
            Some("sha256:remotedigest")
        );

        // Plan removal with critical volume: refusing delete_data without allow_critical
        let mut critical = BTreeMap::new();
        critical.insert("/data".to_owned(), "Node identity".to_owned());
        let plan = engine
            .plan_removal("pawns", Some(&critical), cancel.clone())
            .await
            .unwrap();
        assert!(plan.has_critical());

        let mut refuse_opts = RemoveOptions::default();
        refuse_opts.delete_data = true;
        refuse_opts.allow_critical = false;
        let err = engine
            .remove(&held, &plan, 1, refuse_opts, cancel.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, ContainerError::Conflict(_)));

        // Bound session removal with allow_critical=true deletes container and volume
        let session = engine.open_session(cancel.clone()).await.unwrap();
        assert!(session.session_id().contains("MOCK-DAEMON-1"));
        let mut allow_opts = RemoveOptions::default();
        allow_opts.delete_data = true;
        allow_opts.allow_critical = true;
        session
            .remove(&held, &plan, 1, allow_opts, cancel.clone())
            .await
            .unwrap();
        assert_eq!(state.lock().unwrap().volumes_deleted, vec!["vol-data"]);

        handle.abort();
    }

    #[tokio::test]
    async fn go_labels_pull_error_owner_rollback_hardening_and_copy_volume_guard() {
        let (engine, state, handle) = start_mock_daemon().await;
        let cancel = CancellationToken::new();
        let locker = SlugLocker::new();

        // C3: Pre-seed a Go Desktop container (runtime=existing-docker) and a Go proxied copy (cashpilot.proxy=7)
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-pawns".to_owned(),
                json!({
                    "Id": "go-primary-1",
                    "Name": "/cashpilot-pawns",
                    "Image": "iproyal/pawns-cli:latest",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true",
                        "cashpilot.runtime": "existing-docker",
                        "cashpilot.service": "pawns",
                        "cashpilot.version": "1"
                    },
                    "HostConfig": { "CapDrop": ["ALL"] }
                }),
            );
            g.containers.insert(
                "cashpilot-pawns-p7".to_owned(),
                json!({
                    "Id": "go-proxied-7",
                    "Name": "/cashpilot-pawns-p7",
                    "Image": "iproyal/pawns-cli:latest",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true",
                        "cashpilot.runtime": "existing-docker",
                        "cashpilot.service": "pawns",
                        "cashpilot.proxy": "7"
                    },
                    "HostConfig": {}
                }),
            );
            // Worker container with same name for another slug must be refused by M5 owner check
            g.containers.insert(
                "cashpilot-honeygain".to_owned(),
                json!({
                    "Id": "worker-hg-1",
                    "Name": "/cashpilot-honeygain",
                    "Image": "honeygain/honeygain:latest",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true",
                        "cashpilot.service": "honeygain",
                        "cashpilot.deployed-by": "worker"
                    },
                    "HostConfig": {}
                }),
            );
        }

        // C3: list() sees Go primary, excludes Go proxied copy and worker container
        let listed = engine.list(cancel.clone()).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].container_id, "go-primary-1");

        // C3: container_shapes() sees Go primary for drift
        let shapes = engine.container_shapes(cancel.clone()).await.unwrap();
        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].slug, "pawns");

        // C3: remove_all_proxied removes the Go proxied copy (cashpilot.proxy=7)
        let (held_pawns, _g1) = locker.try_lock("pawns").unwrap();
        let sess = engine.open_session(cancel.clone()).await.unwrap();
        let removed_proxied = sess
            .remove_all_proxied(&held_pawns, "pawns", None, cancel.clone())
            .await
            .unwrap();
        assert_eq!(removed_proxied, vec!["go-proxied-7"]);

        // M5: Deploying over a worker-owned container is refused with Conflict
        let (held_hg, _g2) = locker.try_lock("honeygain").unwrap();
        let mut hg_spec = DeploySpec::default();
        hg_spec.slug = "honeygain".to_owned();
        hg_spec.image = "honeygain/honeygain:latest".to_owned();
        let err = engine
            .deploy(&held_hg, &hg_spec, open_gate(), &|_| {}, cancel.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, ContainerError::Conflict(_)));

        // M6: Disallowed device /dev/sda is refused
        let mut bad_dev = DeploySpec::default();
        bad_dev.slug = "pawns".to_owned();
        bad_dev.image = "iproyal/pawns-cli:latest".to_owned();
        bad_dev.devices = vec!["/dev/sda:/dev/sda".to_owned()];
        assert!(
            engine
                .deploy(&held_pawns, &bad_dev, open_gate(), &|_| {}, cancel.clone())
                .await
                .is_err()
        );

        // M4: Pull stream error fails deploy
        state.lock().unwrap().pull_error = Some("toomanyrequests".to_owned());
        let mut pawns_spec = DeploySpec::default();
        pawns_spec.slug = "pawns".to_owned();
        pawns_spec.image = "iproyal/pawns-cli:latest".to_owned();
        let pull_err = engine
            .deploy(
                &held_pawns,
                &pawns_spec,
                open_gate(),
                &|_| {},
                cancel.clone(),
            )
            .await
            .unwrap_err();
        assert!(pull_err.to_string().contains("toomanyrequests"));
        state.lock().unwrap().pull_error = None;

        // M5: Failed create rolls back set-aside Go primary container and restarts it
        state.lock().unwrap().fail_create = true;
        let create_err = engine
            .deploy(
                &held_pawns,
                &pawns_spec,
                open_gate(),
                &|_| {},
                cancel.clone(),
            )
            .await
            .unwrap_err();
        assert!(create_err.to_string().contains("injected create failure"));
        let restored = engine.inspect("pawns", 1, cancel.clone()).await.unwrap();
        assert_eq!(restored.container_id, "go-primary-1");
        assert_eq!(restored.status, "running");
        state.lock().unwrap().fail_create = false;

        // M7 & M6: NVIDIA GPU defaults to Count=1, PidsLimit=512, Init=true, Memory parsed
        pawns_spec.gpus = vec!["nvidia".to_owned()];
        pawns_spec
            .labels
            .insert(LABEL_MEM_LIMIT_HINT.to_owned(), "512m".to_owned());
        engine
            .deploy(
                &held_pawns,
                &pawns_spec,
                open_gate(),
                &|_| {},
                cancel.clone(),
            )
            .await
            .unwrap();
        {
            let g = state.lock().unwrap();
            let c = g.containers.get("cashpilot-pawns").unwrap();
            assert_eq!(c["HostConfig"]["PidsLimit"], json!(512));
            assert_eq!(c["HostConfig"]["Init"], json!(true));
            assert_eq!(c["HostConfig"]["Memory"], json!(512 * 1024 * 1024));
            assert_eq!(c["HostConfig"]["DeviceRequests"][0]["Count"], json!(1));
            assert_eq!(c["Labels"]["cashpilot.runtime"], json!("existing-docker"));
            assert_eq!(c["Labels"]["cashpilot.version"], json!("1"));
        }

        // M8: remove_copy refuses to delete a volume not mounted by copy 2
        let mut copy2_spec = DeploySpec::default();
        copy2_spec.slug = "pawns".to_owned();
        copy2_spec.image = "iproyal/pawns-cli:latest".to_owned();
        copy2_spec.instance = 2;
        engine
            .deploy(
                &held_pawns,
                &copy2_spec,
                open_gate(),
                &|_| {},
                cancel.clone(),
            )
            .await
            .unwrap();
        sess.remove_copy(
            &held_pawns,
            "pawns",
            2,
            10,
            &["primary-secret-vol".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        assert!(
            !state
                .lock()
                .unwrap()
                .volumes_deleted
                .contains(&"primary-secret-vol".to_owned()),
            "remove_copy must never delete a volume not mounted by the copy"
        );

        handle.abort();
    }

    /// Deploy copy `instance` of pawns on the mock and return its session.
    async fn deployed_pawns(
        engine: &DockerEngine,
        held: &HeldSlug,
        instance: u32,
    ) -> Box<dyn BoundContainerSession> {
        let cancel = CancellationToken::new();
        let mut spec = DeploySpec::default();
        spec.slug = "pawns".to_owned();
        spec.image = "iproyal/pawns-cli:latest".to_owned();
        spec.instance = instance;
        engine
            .deploy(held, &spec, open_gate(), &|_| {}, cancel.clone())
            .await
            .unwrap();
        engine.open_session(cancel).await.unwrap()
    }

    /// Cancel `cancel` once a request containing `pat` reached the mock.
    async fn cancel_when_seen(
        state: &Arc<Mutex<MockDaemonState>>,
        pat: &str,
        cancel: &CancellationToken,
    ) {
        for _ in 0..500 {
            if state
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|r| r.contains(pat))
            {
                cancel.cancel();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("request {pat} never arrived");
    }

    fn requests_with(state: &Arc<Mutex<MockDaemonState>>, pat: &str) -> usize {
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.contains(pat))
            .count()
    }

    /// Go removeCopyVolumes (copies.go:290-310): after the copy is gone every own volume
    /// is tried, and the ones Docker refused come back as a volumes-left error that names
    /// them, told apart from a copy that did not go.
    #[tokio::test]
    async fn remove_copy_tries_every_own_volume_and_reports_the_ones_left() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = deployed_pawns(&engine, &held, 2).await;
        {
            let mut g = state.lock().unwrap();
            g.extra_mounts = vec!["copy2-a".to_owned(), "copy2-b".to_owned()];
            g.refuse_volumes = vec!["copy2-a".to_owned()];
        }
        let err = sess
            .remove_copy(
                &held,
                "pawns",
                2,
                10,
                &["copy2-a".to_owned(), "copy2-b".to_owned()],
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(is_volumes_left(&err), "not a volumes-left error: {err}");
        let msg = err.to_string();
        assert!(msg.contains("copy2-a ("), "{msg}");
        assert!(!msg.contains("copy2-b"), "{msg}");
        let g = state.lock().unwrap();
        assert_eq!(
            g.volumes_deleted,
            vec!["copy2-b"],
            "every own volume is tried"
        );
        assert!(
            !g.containers.contains_key("cashpilot-pawns-2"),
            "the copy went"
        );
        drop(g);
        // A copy that did not go is not a volumes-left error.
        assert!(!is_volumes_left(&ContainerError::Failed("boom".to_owned())));
        handle.abort();
    }

    /// Go removeCopyWith handles a rollback that left only the set-aside copy:
    /// remove that container and then clean its own mounted volumes.
    #[tokio::test]
    async fn remove_copy_removes_a_copy_left_only_set_aside() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = deployed_pawns(&engine, &held, 2).await;
        {
            let mut g = state.lock().unwrap();
            g.extra_mounts = vec!["copy2-only".to_owned()];
            let mut aside = g.containers.remove("cashpilot-pawns-2").unwrap();
            aside["Name"] = json!("/cashpilot-pawns-2-replaced");
            g.containers
                .insert("cashpilot-pawns-2-replaced".to_owned(), aside);
        }
        sess.remove_copy(
            &held,
            "pawns",
            2,
            10,
            &["copy2-only".to_owned()],
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let g = state.lock().unwrap();
        assert!(!g.containers.contains_key("cashpilot-pawns-2-replaced"));
        assert_eq!(g.volumes_deleted, vec!["copy2-only"]);
        handle.abort();
    }

    /// Go passes ctx into every engine call of RemoveCopy (copies.go:254-288): a cancel
    /// during the stop ends the removal before the copy is removed.
    #[tokio::test]
    async fn cancel_during_copy_stop_ends_the_copy_removal() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = deployed_pawns(&engine, &held, 2).await;
        state.lock().unwrap().hold = Some(("/stop".to_owned(), std::time::Duration::from_secs(30)));
        let cancel = CancellationToken::new();
        let started = std::time::Instant::now();
        let (res, ()) = tokio::join!(
            sess.remove_copy(&held, "pawns", 2, 10, &[], None, cancel.clone()),
            cancel_when_seen(&state, "/stop", &cancel),
        );
        assert_eq!(res, Err(ContainerError::Cancelled));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(
            requests_with(&state, "DELETE /"),
            0,
            "nothing removed after the cancel"
        );
        assert!(
            state
                .lock()
                .unwrap()
                .containers
                .contains_key("cashpilot-pawns-2")
        );
        handle.abort();
    }

    /// Go Remove stops and deletes the container it was given by ID (runtime.go:1026-1029,
    /// :1057, :1074): a name that moves to another container mid-removal is not followed.
    #[tokio::test]
    async fn remove_deletes_the_verified_container_by_id_not_whoever_holds_the_name() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = deployed_pawns(&engine, &held, 1).await;
        let plan = engine
            .plan_removal("pawns", None, CancellationToken::new())
            .await
            .unwrap();
        let verified = state.lock().unwrap().containers["cashpilot-pawns"]["Id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(plan.container_id, verified);
        state.lock().unwrap().hold =
            Some(("/stop".to_owned(), std::time::Duration::from_millis(300)));
        let mut opts = RemoveOptions::default();
        opts.stop_timeout_secs = Some(10);
        // Once the stop is in flight, another client renames the verified container and
        // gives the name to a different one.
        let swap = async {
            for _ in 0..500 {
                if requests_with(&state, "/stop") > 0 {
                    let mut g = state.lock().unwrap();
                    let mut moved = g.containers.remove("cashpilot-pawns").unwrap();
                    moved["Name"] = json!("/cashpilot-pawns-elsewhere");
                    g.containers
                        .insert("cashpilot-pawns-elsewhere".to_owned(), moved);
                    let mut other = desktop_container(
                        "impostor-1",
                        "cashpilot-pawns",
                        "sha256:img1",
                        "running",
                    );
                    other["Labels"]["cashpilot.service"] = json!("pawns");
                    g.containers.insert("cashpilot-pawns".to_owned(), other);
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("the stop never arrived");
        };
        let (res, ()) = tokio::join!(
            sess.remove(&held, &plan, 1, opts, CancellationToken::new()),
            swap,
        );
        res.unwrap();
        let g = state.lock().unwrap();
        assert_eq!(
            g.containers.get("cashpilot-pawns").map(|c| c["Id"].clone()),
            Some(json!("impostor-1")),
            "the container that took the name stays"
        );
        assert_eq!(
            g.containers.get("cashpilot-pawns").unwrap()["Status"],
            json!("running")
        );
        assert!(g.containers.values().all(|c| c["Id"] != json!(verified)));
        drop(g);
        assert_eq!(
            requests_with(&state, &format!("DELETE /v1.45/containers/{verified}")),
            1
        );
        handle.abort();
    }

    /// Go Remove (runtime.go:1019-1089) passes ctx into every engine call: a cancel during
    /// the stop ends the removal before the container is removed.
    #[tokio::test]
    async fn cancel_during_remove_stop_ends_the_removal() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = deployed_pawns(&engine, &held, 1).await;
        let plan = engine
            .plan_removal("pawns", None, CancellationToken::new())
            .await
            .unwrap();
        state.lock().unwrap().hold = Some(("/stop".to_owned(), std::time::Duration::from_secs(30)));
        let mut opts = RemoveOptions::default();
        opts.stop_timeout_secs = Some(10);
        let cancel = CancellationToken::new();
        let started = std::time::Instant::now();
        let (res, ()) = tokio::join!(
            sess.remove(&held, &plan, 1, opts, cancel.clone()),
            cancel_when_seen(&state, "/stop", &cancel),
        );
        assert_eq!(res, Err(ContainerError::Cancelled));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the cancel aborts the step in flight"
        );
        assert_eq!(
            requests_with(&state, "DELETE /"),
            0,
            "nothing removed after the cancel"
        );
        assert!(
            state
                .lock()
                .unwrap()
                .containers
                .contains_key("cashpilot-pawns")
        );
        handle.abort();
    }

    /// D11. A cancel while a removed copy's volume is deleted is reported as that volume
    /// left on disk, as Go's cancelled `VolumeRemove` is (copies.go:297-305): the copy is
    /// already gone, so a plain cancel would hide the volume.
    #[tokio::test]
    async fn cancel_during_a_copy_volume_delete_reports_the_volume_left() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        state.lock().unwrap().extra_mounts = vec!["copy2-only".to_owned()];
        let sess = deployed_pawns(&engine, &held, 2).await;
        state.lock().unwrap().hold = Some((
            "DELETE /v1.45/volumes/".to_owned(),
            std::time::Duration::from_secs(30),
        ));
        let cancel = CancellationToken::new();
        let volumes = ["copy2-only".to_owned()];
        let (res, ()) = tokio::join!(
            sess.remove_copy(&held, "pawns", 2, 10, &volumes, None, cancel.clone()),
            cancel_when_seen(&state, "DELETE /v1.45/volumes/", &cancel),
        );
        match res {
            Err(ContainerError::VolumesLeft(left)) => {
                assert_eq!(left.len(), 1, "{left:?}");
                assert!(left[0].contains("copy2-only"), "{left:?}");
            }
            other => panic!("the volume left on disk is not reported: {other:?}"),
        }
        handle.abort();
    }

    /// Opening the unbound remove session itself honors cancellation instead of
    /// waiting for the engine handshake to finish.
    #[tokio::test]
    async fn cancel_during_remove_session_open_returns_promptly() {
        let (engine, state, handle) = start_mock_daemon().await;
        state.lock().unwrap().hold =
            Some(("/_ping".to_owned(), std::time::Duration::from_secs(30)));
        let locker = SlugLocker::new();
        let (held, _guard) = locker.try_lock("pawns").unwrap();
        let cancel = CancellationToken::new();
        let plan = RemovalPlan {
            slug: "pawns".to_owned(),
            ..RemovalPlan::default()
        };
        let started = std::time::Instant::now();
        let (res, ()) = tokio::join!(
            engine.remove(&held, &plan, 1, RemoveOptions::default(), cancel.clone()),
            cancel_when_seen(&state, "/_ping", &cancel),
        );
        assert_eq!(res, Err(ContainerError::Cancelled));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(requests_with(&state, "DELETE /"), 0);
        handle.abort();
    }

    /// Go removeAllProxied (proxied.go:1593-1617) passes ctx into every removal: a cancel
    /// while one proxied copy is being removed leaves the next one alone.
    #[tokio::test]
    async fn cancel_during_proxied_removal_leaves_the_rest() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            for n in [7, 8] {
                g.containers.insert(
                    format!("cashpilot-pawns-p{n}"),
                    json!({
                        "Id": format!("proxied-{n}"),
                        "Name": format!("/cashpilot-pawns-p{n}"),
                        "Image": "iproyal/pawns-cli:latest",
                        "Status": "running",
                        "Env": [],
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.runtime": "existing-docker",
                            "cashpilot.service": "pawns",
                            "cashpilot.proxy": n.to_string()
                        },
                        "HostConfig": {}
                    }),
                );
            }
            g.hold = Some(("DELETE /".to_owned(), std::time::Duration::from_secs(30)));
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let sess = engine.open_session(CancellationToken::new()).await.unwrap();
        let cancel = CancellationToken::new();
        let started = std::time::Instant::now();
        let (res, ()) = tokio::join!(
            sess.remove_all_proxied(&held, "pawns", None, cancel.clone()),
            cancel_when_seen(&state, "DELETE /", &cancel),
        );
        assert_eq!(res, Err(ContainerError::Cancelled));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the cancel aborts the step in flight"
        );
        assert_eq!(
            requests_with(&state, "DELETE /"),
            1,
            "the next removal never starts"
        );
        handle.abort();
    }

    /// Go removeAllProxied stops each pair before removal, removes earners before
    /// tunnels, and drops an isolated tunnel's gate network afterward.
    #[tokio::test]
    async fn remove_all_proxied_stops_orders_and_drops_gate() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "proxied-earner".to_owned(),
                json!({
                    "Id": "proxied-earner-id",
                    "Name": "/proxied-earner",
                    "Image": "earner",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.service": "pawns", "cashpilot.proxy": "7"
                    }, "HostConfig": {}
                }),
            );
            // Named so the daemon lists the tunnel before its earner.
            g.containers.insert(
                "a-proxied-tunnel".to_owned(),
                json!({
                    "Id": "proxied-tunnel-id",
                    "Name": "/a-proxied-tunnel",
                    "Image": "tunnel",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.service": "pawns", "cashpilot.proxy": "7", "cashpilot.role": ROLE_TUNNEL,
                        "cashpilot.gate": "tag7"
                    }, "HostConfig": {}
                }),
            );
            g.containers.insert(
                "cashpilot-tunnel-gate-tag7".to_owned(),
                json!({
                    "Id": "proxied-gate-id",
                    "Name": "/cashpilot-tunnel-gate-tag7",
                    "Image": "gate",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.gate-of": "tag7"
                    }, "HostConfig": {}
                }),
            );
            g.network_labels.insert(
                "cashpilot-tunnel-gate-tag7".to_owned(),
                BTreeMap::from([(LABEL_GATE_OF.to_owned(), "tag7".to_owned())]),
            );
        }
        let locker = SlugLocker::new();
        let (held, _guard) = locker.try_lock("pawns").unwrap();
        let session = engine.open_session(CancellationToken::new()).await.unwrap();
        let removed = session
            .remove_all_proxied(&held, "pawns", None, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(removed, vec!["proxied-earner-id", "proxied-tunnel-id"]);
        let requests = state.lock().unwrap().requests.clone();
        let lifecycle: Vec<String> = requests
            .into_iter()
            .filter(|r| {
                r.contains("/stop")
                    || r.contains("DELETE /v1.45/containers/")
                    || r.contains("DELETE /v1.45/networks/")
            })
            .map(|r| r.replace("/v1.45", ""))
            .collect();
        assert_eq!(
            lifecycle,
            vec![
                "POST /containers/proxied-earner-id/stop",
                "DELETE /containers/proxied-earner-id",
                "POST /containers/proxied-tunnel-id/stop",
                "DELETE /containers/proxied-tunnel-id",
                "POST /containers/proxied-gate-id/stop",
                "DELETE /containers/proxied-gate-id",
                "DELETE /networks/network-cashpilot-tunnel-gate-tag7",
            ]
        );
        handle.abort();
    }

    /// Docker refuses to delete a copy that was just stopped. Nothing starts it here, since
    /// its tunnel was not checked; the error says which container may be off. A refused
    /// tunnel says nothing of the kind: its earner is gone by then.
    #[tokio::test]
    async fn a_refused_proxied_delete_says_which_copy_may_be_stopped() {
        for (refused, left) in [("earner-id", 2), ("tunnel-id", 1)] {
            let (engine, state, handle) = start_mock_daemon().await;
            {
                let mut g = state.lock().unwrap();
                for (id, name, role) in [
                    ("tunnel-id", "cashpilot-tunnel-7", "tunnel"),
                    ("earner-id", "cashpilot-pawns-proxy-7", ""),
                ] {
                    g.containers.insert(
                        name.to_owned(),
                        json!({
                            "Id": id, "Name": format!("/{name}"), "Image": "img",
                            "Status": "running", "Env": [], "HostConfig": {},
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                                "cashpilot.service": "pawns", "cashpilot.proxy": "7",
                                "cashpilot.role": role
                            }
                        }),
                    );
                }
                g.refuse_delete_once = Some(refused.to_owned());
            }
            let locker = SlugLocker::new();
            let (held, _guard) = locker.try_lock("pawns").unwrap();
            let session = engine.open_session(CancellationToken::new()).await.unwrap();
            let err = session
                .remove_all_proxied(&held, "pawns", None, CancellationToken::new())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("injected removal failure"), "{err}");
            assert_eq!(
                err.contains("cashpilot-pawns-proxy-7 may be stopped now"),
                refused == "earner-id",
                "{err}"
            );
            assert_eq!(err.contains("may be stopped"), refused == "earner-id");
            assert_eq!(state.lock().unwrap().containers.len(), left);
            assert_eq!(requests_with(&state, "/start"), 0);
            handle.abort();
        }
    }

    #[tokio::test]
    async fn proxied_cleanup_leaves_unowned_or_absent_gates_alone() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "proxied-tunnel-mismatch".to_owned(),
                json!({
                    "Id": "proxied-tunnel-mismatch-id",
                    "Name": "/proxied-tunnel-mismatch",
                    "Image": "tunnel",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.service": "pawns", "cashpilot.proxy": "8",
                        "cashpilot.role": ROLE_TUNNEL, "cashpilot.gate": "tag8"
                    }, "HostConfig": {}
                }),
            );
            g.containers.insert(
                "cashpilot-tunnel-gate-tag8".to_owned(),
                json!({
                    "Id": "unowned-gate-id",
                    "Name": "/cashpilot-tunnel-gate-tag8",
                    "Image": "gate",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.gate-of": "other-tag"
                    }, "HostConfig": {}
                }),
            );
            g.network_labels.insert(
                "cashpilot-tunnel-gate-tag8".to_owned(),
                BTreeMap::from([(LABEL_GATE_OF.to_owned(), "other-tag".to_owned())]),
            );
            g.containers.insert(
                "proxied-tunnel-absent".to_owned(),
                json!({
                    "Id": "proxied-tunnel-absent-id",
                    "Name": "/proxied-tunnel-absent",
                    "Image": "tunnel",
                    "Status": "running",
                    "Env": [],
                    "Labels": {
                        "cashpilot.managed": "true", "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                        "cashpilot.service": "pawns", "cashpilot.proxy": "9",
                        "cashpilot.role": ROLE_TUNNEL, "cashpilot.gate": "tag9"
                    }, "HostConfig": {}
                }),
            );
        }
        let locker = SlugLocker::new();
        let (held, _guard) = locker.try_lock("pawns").unwrap();
        let session = engine.open_session(CancellationToken::new()).await.unwrap();
        session
            .remove_all_proxied(&held, "pawns", None, CancellationToken::new())
            .await
            .unwrap();
        let requests = state.lock().unwrap().requests.clone();
        assert!(
            !requests
                .iter()
                .any(|r| r.contains("/containers/unowned-gate-id"))
        );
        // The network is inspected to check its owner label, but never deleted.
        assert!(
            !requests
                .iter()
                .any(|r| r.starts_with("DELETE ") && r.contains("/networks/"))
        );
        handle.abort();
    }

    fn fast_timing() -> SettleTiming {
        SettleTiming {
            poll: std::time::Duration::from_millis(20),
            grace: std::time::Duration::from_millis(200),
            look_timeout: std::time::Duration::from_secs(2),
        }
    }

    fn desktop_container(id: &str, name: &str, image_id: &str, status: &str) -> Value {
        json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Image": "ghcr.io/sia/hostd:2",
            "ImageId": image_id,
            "Status": status,
            "Env": [],
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": DESKTOP_RUNTIME_LABEL,
                "cashpilot.service": "sia-hostd",
                "cashpilot.version": "1"
            },
            "HostConfig": {"NetworkMode": "bridge"}
        })
    }

    fn update_spec() -> DeploySpec {
        let mut spec = DeploySpec::default();
        spec.slug = "sia-hostd".to_owned();
        spec.image = "ghcr.io/sia/hostd:2".to_owned();
        spec.settle_seconds = 1;
        spec
    }

    /// Go runtime.go:689-737 and imageupdate.go:176-260: a replacement that exits inside its
    /// check period is undone, the old container runs again under its name, and the old
    /// image stays. Reverting the settle call makes the deploy succeed and this fails.
    #[tokio::test]
    async fn image_update_that_exits_in_its_check_is_rolled_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.exits_image = Some("sha256:new".to_owned());
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(
                &held,
                &update_spec(),
                open_gate(),
                &|_| {},
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(is_image_update_undone(&err), "{err}");
        assert!(err.to_string().contains("stopped (exited)"), "{err}");
        assert!(err.to_string().contains("is running again"), "{err}");
        let g = state.lock().unwrap();
        let back = g.containers.get("cashpilot-sia-hostd").unwrap();
        assert_eq!(back["Id"], json!("old-1"));
        assert_eq!(back["Status"], json!("running"));
        assert!(!g.containers.contains_key("cashpilot-sia-hostd-replaced"));
        assert_eq!(g.containers.len(), 1, "the new container is gone");
        assert!(g.images_deleted.is_empty());
        drop(g);
        assert!(!engine.settling.pending("cashpilot-sia-hostd"));
        handle.abort();
    }

    /// A cancel that arrives while the pull is in flight aborts it, and the running node is
    /// not touched: Go pulls with the deploy's ctx (runtime.go:423, 1530-1531).
    #[tokio::test]
    async fn cancel_during_the_pull_leaves_the_running_container_alone() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        state.lock().unwrap().pull_hold = Some(std::time::Duration::from_secs(30));
        let cancel = CancellationToken::new();
        // Cancel once the daemon holds the pull in flight.
        let canceller = {
            let cancel = cancel.clone();
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                while state.lock().unwrap().pulls_started == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                cancel.cancel();
            })
        };
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            engine.deploy(&held, &update_spec(), open_gate(), &|_| {}, cancel.clone()),
        )
        .await
        .expect("a cancel must abort the held pull")
        .unwrap_err();
        canceller.await.unwrap();
        assert!(matches!(err, ContainerError::Cancelled), "{err}");
        let g = state.lock().unwrap();
        assert_eq!(g.pulls_started, 1);
        assert_eq!(g.containers.len(), 1);
        let still = g.containers.get("cashpilot-sia-hostd").unwrap();
        assert_eq!(still["Id"], json!("old-1"));
        assert_eq!(still["Status"], json!("running"));
        drop(g);
        handle.abort();
    }

    /// R5-m1. The real rollback's error reads its reason once: Go's `ImageUpdateUndone`
    /// wraps the check's own error (imageupdate.go:171-176) and `rollBack` adds what was
    /// put back (runtime.go:629-646). `update_service` records the text after the prefix
    /// as the history detail, so no "container operation failed" lead may reach it.
    #[tokio::test]
    async fn image_update_undone_detail_reads_its_reason_once() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.exits_image = Some("sha256:new".to_owned());
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(
                &held,
                &update_spec(),
                open_gate(),
                &|_| {},
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(is_image_update_undone(&err), "{err}");
        let ContainerError::Failed(msg) = &err else {
            panic!("{err:?}");
        };
        let detail = msg.strip_prefix(IMAGE_UPDATE_UNDONE_PREFIX).unwrap();
        assert_eq!(
            detail,
            "The new container of cashpilot-sia-hostd stopped (exited) within its 1 s check. The previous container was put back and is running again"
        );
        assert!(!detail.contains("container operation"), "{detail}");
        assert!(!err.to_string().contains("container operation"), "{err}");
        handle.abort();
    }

    /// Go imageupdate.go:262-330: a known failure line in the new container's log undoes
    /// the update, unless its `unless` line follows.
    #[tokio::test]
    async fn image_update_with_a_failure_line_is_rolled_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.image_logs.insert(
                "sha256:new".to_owned(),
                "boot\nFATAL: wallet seed rejected\n".to_owned(),
            );
        }
        let mut spec = update_spec();
        spec.labels.insert(
            LABEL_HEALTH_SIGNALS_HINT.to_owned(),
            json!([{"means": "a rejected seed", "pattern": "seed rejected", "unless": ""}])
                .to_string(),
        );
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(is_image_update_undone(&err), "{err}");
        assert!(err.to_string().contains("a rejected seed"), "{err}");
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["Id"],
            json!("old-1")
        );
        handle.abort();
    }

    /// D4. A look Docker does not answer in time must not cost the rollback its engine
    /// connection. Go cancels only that look; its next request, here the rollback's, rides
    /// a new connection (imageupdate.go:197-199, runtime.go:323). Without the redial the
    /// rollback runs on the cut-off pinned connection and the old container stays set
    /// aside, stopped.
    #[tokio::test]
    async fn timed_out_look_still_lets_the_rollback_put_the_old_container_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(SettleTiming {
            poll: std::time::Duration::from_millis(20),
            grace: std::time::Duration::from_millis(200),
            look_timeout: std::time::Duration::from_millis(500),
        });
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.logs_hold_once = Some(std::time::Duration::from_secs(60));
        }
        let mut spec = update_spec();
        spec.labels.insert(
            LABEL_HEALTH_SIGNALS_HINT.to_owned(),
            json!([{"means": "a rejected seed", "pattern": "seed rejected", "unless": ""}])
                .to_string(),
        );
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the rollback must not wait on the cut-off look")
        .unwrap_err();
        assert!(is_image_update_undone(&err), "{err}");
        assert!(err.to_string().contains("did not say enough"), "{err}");
        assert!(err.to_string().contains("is running again"), "{err}");
        let g = state.lock().unwrap();
        let back = g.containers.get("cashpilot-sia-hostd").unwrap();
        assert_eq!(back["Id"], json!("old-1"));
        assert_eq!(back["Status"], json!("running"));
        assert_eq!(g.containers.len(), 1, "the new container is gone");
        drop(g);
        handle.abort();
    }

    /// D4. A look whose request fails on the connection, here Docker dropping it while
    /// the log is read, leaves the pinned connection closed. Go's pooled client takes a
    /// new connection for the next request after any failed one (imageupdate.go:197-199,
    /// runtime.go:323), so the next look still sees the failure line and the rollback
    /// still puts the old container back. Without the redial every later request,
    /// the rollback's included, fails on the closed connection.
    #[tokio::test]
    async fn dropped_connection_in_a_look_still_lets_the_rollback_put_the_old_container_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.image_logs.insert(
                "sha256:new".to_owned(),
                "boot\nFATAL: wallet seed rejected\n".to_owned(),
            );
            g.logs_drop_once = true;
        }
        let mut spec = update_spec();
        spec.labels.insert(
            LABEL_HEALTH_SIGNALS_HINT.to_owned(),
            json!([{"means": "a rejected seed", "pattern": "seed rejected", "unless": ""}])
                .to_string(),
        );
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the deploy must end")
        .unwrap_err();
        assert!(is_image_update_undone(&err), "{err}");
        assert!(err.to_string().contains("a rejected seed"), "{err}");
        assert!(err.to_string().contains("is running again"), "{err}");
        let g = state.lock().unwrap();
        assert!(!g.logs_drop_once, "the log read was dropped once");
        let back = g.containers.get("cashpilot-sia-hostd").unwrap();
        assert_eq!(back["Id"], json!("old-1"));
        assert_eq!(back["Status"], json!("running"));
        assert_eq!(g.containers.len(), 1, "the new container is gone");
        drop(g);
        handle.abort();
    }

    fn retyped(mut tar: Vec<u8>, typeflag: u8) -> Vec<u8> {
        tar[156] = typeflag;
        tar[148..156].copy_from_slice(b"        ");
        let sum: u32 = tar[..512].iter().map(|&b| u32::from(b)).sum();
        tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar
    }

    /// D3. The archive of a wallet file is cut at 128 KiB while it arrives, as Go reads it
    /// through `io.LimitReader(res.Content, maxSeedFileBytes*2)` (seedfile.go:555-570):
    /// a 200 KiB entry before the file leaves the archive ending early, a 200 KiB file is
    /// refused by its size, and the pinned connection still works after either.
    #[tokio::test]
    async fn wallet_archive_is_cut_at_128_kib_while_it_arrives() {
        let (engine, state, handle) = start_mock_daemon().await;
        let session = engine.open_engine_session().await.unwrap();
        let big = vec![b'a'; 200 << 10];

        // A non-regular 200 KiB entry, then the file: Go's tar reader runs out of input
        // while it skips the entry. Read whole, the file after it would be found.
        let mut archive = retyped(wallet::secret_file_tar("blob", &big), b'7');
        archive.truncate(512 + big.len());
        archive.extend(wallet::secret_file_tar("seed.yml", b"phrase: x\n"));
        state.lock().unwrap().raw_archive = Some(archive);
        let got = wallet::read_container_file(&session, "cid", "/data/seed.yml").await;
        assert_eq!(got, Err("the archive ends early".to_owned()));

        // A 200 KiB file: refused by its header's size, as Go does before reading it.
        state.lock().unwrap().raw_archive = Some(wallet::secret_file_tar("seed.yml", &big));
        let got = wallet::read_container_file(&session, "cid", "/data/seed.yml").await;
        assert_eq!(
            got,
            Err("the file is larger than a wallet file can be".to_owned())
        );

        // The cut falls exactly between a skipped entry and the file: the prefix kept is
        // whole entries, and still says nothing about a file after them.
        let fits = vec![b'a'; (128 << 10) - 512];
        let mut archive = retyped(wallet::secret_file_tar("blob", &fits), b'7');
        archive.truncate(512 + fits.len());
        archive.extend(wallet::secret_file_tar("seed.yml", b"phrase: x\n"));
        state.lock().unwrap().raw_archive = Some(archive);
        let got = wallet::read_container_file(&session, "cid", "/data/seed.yml").await;
        assert_eq!(got, Err("the archive ends early".to_owned()));

        // The rest of each answer was read and dropped: the connection still serves.
        assert!(api::get_version(&session).await.is_ok());
        session.close().await;
        handle.abort();
    }

    /// Go runtime.go:719-743: an update that passes its check removes the old container
    /// and its image, and takes the mark away.
    #[tokio::test]
    async fn image_update_that_passes_removes_old_container_and_image() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
        }
        let mut spec = update_spec();
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let g = state.lock().unwrap();
        assert_ne!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
        assert!(!g.containers.contains_key("cashpilot-sia-hostd-replaced"));
        assert_eq!(g.images_deleted, vec!["sha256:old".to_owned()]);
        drop(g);
        assert!(!engine.settling.pending("cashpilot-sia-hostd"));
        handle.abort();
    }

    /// The check and the deploy name a build by the ID of its image. A digest is not one: it says
    /// nothing about which build is on this computer.
    #[tokio::test]
    async fn image_update_installs_the_build_the_check_found_and_no_digest() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
        }
        // What the check of an update does.
        let (tag, cancel) = ("ghcr.io/sia/hostd:2", CancellationToken::new());
        engine.pull(tag, cancel.clone()).await.unwrap();
        let found = engine.local_image(tag, cancel).await.unwrap().unwrap();
        assert_eq!(found.id, "sha256:new");
        assert_eq!(found.repo_digests, ["repo@sha256:localdigest"]);
        assert_eq!(found.created, "2026-12-20T00:00:00Z");
        let mut spec = update_spec();
        spec.expect_image = Some("sha256:localdigest".to_owned());
        let locker = SlugLocker::new();
        let (held, guard) = locker.try_lock("sia-hostd").unwrap();
        let deploy = engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new());
        let refused = deploy.await.unwrap_err();
        assert!(refused.to_string().contains("moved"), "{refused}");
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["Id"],
            json!("old-1")
        );
        drop(guard);
        spec.expect_image = Some(found.id);
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let g = state.lock().unwrap();
        assert_ne!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
        assert_eq!(g.images_deleted, vec!["sha256:old".to_owned()]);
        drop(g);
        handle.abort();
    }

    /// Go runtime.go:689: the created container holds another build than the one the
    /// check pulled, so it is undone and the old container runs again.
    #[tokio::test]
    async fn image_update_undoes_a_container_made_from_another_build() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.create_image_id = Some("sha256:newer".to_owned());
        }
        let mut spec = update_spec();
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("while the update created"),
            "{err}"
        );
        let g = state.lock().unwrap();
        assert_eq!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
        assert_eq!(
            g.containers["cashpilot-sia-hostd"]["Status"],
            json!("running")
        );
        assert_eq!(g.containers.len(), 1);
        drop(g);
        handle.abort();
    }

    #[tokio::test]
    async fn create_with_a_lost_reply_removes_the_new_container_and_puts_the_old_one_back() {
        // Go runtime.go:656-671: Docker made the replacement, but its reply never came.
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let mut spec = DeploySpec::default();
        spec.slug = "pawns".to_owned();
        spec.image = "iproyal/pawns-cli:latest".to_owned();
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let old_id = state.lock().unwrap().containers["cashpilot-pawns"]["Id"]
            .as_str()
            .unwrap()
            .to_owned();

        state.lock().unwrap().create_lost_reply = true;
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("did not say which container it created"),
            "{err}"
        );
        {
            let g = state.lock().unwrap();
            let back = &g.containers["cashpilot-pawns"];
            assert_eq!(back["Id"].as_str(), Some(old_id.as_str()));
            assert_eq!(back["Status"], json!("running"));
            assert!(!g.containers.contains_key("cashpilot-pawns-replaced"));
            assert_eq!(g.containers.len(), 1, "{:?}", g.containers.keys());
        }
        assert_eq!(requests_with(&state, "DELETE /v1.45/containers/cid-"), 1);
        handle.abort();
    }

    /// A create that failed with a whole answer that closes the connection (a 500 with
    /// `Connection: close`) leaves the pinned connection finished all the same. The
    /// session goes on over a new checked connection, as for a cut-off create, so the old
    /// container runs again under its name.
    #[tokio::test]
    async fn failed_create_that_closes_the_connection_still_puts_the_old_one_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let mut spec = DeploySpec::default();
        spec.slug = "pawns".to_owned();
        spec.image = "iproyal/pawns-cli:latest".to_owned();
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let old_id = state.lock().unwrap().containers["cashpilot-pawns"]["Id"]
            .as_str()
            .unwrap()
            .to_owned();

        {
            let mut g = state.lock().unwrap();
            g.fail_create = true;
            g.close_once = Some("/containers/create".to_owned());
        }
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("injected create failure"), "{err}");
        {
            let g = state.lock().unwrap();
            assert!(
                g.close_once.is_none(),
                "the create answer closed the connection"
            );
            let back = &g.containers["cashpilot-pawns"];
            assert_eq!(back["Id"].as_str(), Some(old_id.as_str()), "{err}");
            assert_eq!(back["Status"], json!("running"));
            assert!(!g.containers.contains_key("cashpilot-pawns-replaced"));
            assert_eq!(g.containers.len(), 1, "{:?}", g.containers.keys());
        }
        // One create per deploy: the failed one is never sent again.
        assert_eq!(requests_with(&state, "POST /v1.45/containers/create"), 2);
        assert_eq!(requests_with(&state, "DELETE /v1.45/containers/cid-"), 0);
        handle.abort();
    }

    /// A mock with `old-1` running as `cashpilot-sia-hostd`, a pull that leaves
    /// `sha256:new`, a fast check period and a settling folder.
    async fn update_mock() -> (
        DockerEngine,
        Arc<Mutex<MockDaemonState>>,
        tokio::task::JoinHandle<()>,
        tempfile::TempDir,
    ) {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
        }
        (engine, state, handle, dir)
    }

    /// The names the mock holds, and the ID and status of `cashpilot-sia-hostd`.
    fn holder_of_name(
        state: &Arc<Mutex<MockDaemonState>>,
    ) -> (Vec<String>, Option<(Value, Value)>) {
        let g = state.lock().unwrap();
        (
            g.containers.keys().cloned().collect(),
            g.containers
                .get("cashpilot-sia-hostd")
                .map(|c| (c["Id"].clone(), c["Status"].clone())),
        )
    }

    fn deleted_old(state: &Arc<Mutex<MockDaemonState>>) -> bool {
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r.starts_with("DELETE") && r.contains("old-1"))
    }

    /// A deploy cancelled while Docker stops or renames the old container, whose answer
    /// then closes the connection. Go puts the old container back on a new pooled
    /// connection (runtime.go:603-620, setaside.go:267-296); the session goes on over a new
    /// checked one, so the old container runs again under its name and nothing is made.
    #[tokio::test]
    async fn cancel_with_a_closing_answer_to_the_stop_or_rename_puts_the_old_container_back() {
        let mut got = Vec::new();
        let mut want = Vec::new();
        for step in ["/stop", "/rename"] {
            let (engine, state, handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.hold_after = Some((step.to_owned(), std::time::Duration::from_millis(300)));
                g.close_once = Some(step.to_owned());
            }
            let spec = update_spec();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let (res, ()) = tokio::join!(
                engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
                cancel_when_seen(&state, step, &cancel),
            );
            let closed = state.lock().unwrap().close_once.is_none();
            got.push((
                step,
                format!("{:?}", res.map(|_| ())),
                closed,
                requests_with(&state, "/containers/create"),
                holder_of_name(&state),
                deleted_old(&state),
            ));
            want.push((
                step,
                format!("{:?}", Err::<(), _>(ContainerError::Cancelled)),
                true,
                0,
                (
                    vec!["cashpilot-sia-hostd".to_owned()],
                    Some((json!("old-1"), json!("running"))),
                ),
                false,
            ));
            handle.abort();
        }
        assert_eq!(got, want);
    }

    /// An update (`expect_image` set, as the updater sets it) cancelled while Docker makes
    /// the replacement, whose answer then closes the connection. Go never looks at the
    /// made container on a cancelled ctx and rolls back on a new pooled connection
    /// (runtime.go:652-692, :626-646): the replacement goes, the old container runs again
    /// under its name, and the replacement is never started.
    #[tokio::test]
    async fn cancel_during_a_checked_create_with_a_closing_answer_puts_the_old_container_back() {
        let (engine, state, handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.hold_after = Some((
                "/containers/create".to_owned(),
                std::time::Duration::from_millis(300),
            ));
            g.close_once = Some("/containers/create".to_owned());
        }
        let mut spec = update_spec();
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let (res, ()) = tokio::join!(
            engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
            cancel_when_seen(&state, "/containers/create", &cancel),
        );
        assert_eq!(res.map(|_| ()), Err(ContainerError::Cancelled));
        assert!(
            state.lock().unwrap().close_once.is_none(),
            "the create answer closed the connection"
        );
        assert_eq!(requests_with(&state, "POST /v1.45/containers/create"), 1);
        assert_eq!(
            requests_with(&state, "DELETE /v1.45/containers/cid-0001"),
            1
        );
        assert_eq!(requests_with(&state, "cid-0001/start"), 0);
        assert_eq!(
            requests_with(&state, "GET /v1.45/containers/cid-0001/json"),
            0,
            "the made container was looked at after the cancel"
        );
        assert_eq!(
            holder_of_name(&state),
            (
                vec!["cashpilot-sia-hostd".to_owned()],
                Some((json!("old-1"), json!("running")))
            )
        );
        assert!(!deleted_old(&state));
        handle.abort();
    }

    /// An update cancelled while it looks at the made container for the checked build.
    /// Go makes that look on the deploy's ctx and rolls back before any start
    /// (runtime.go:684-687): the replacement is never started, the old container runs
    /// again under its name, and nothing old is deleted.
    #[tokio::test]
    async fn cancel_during_the_image_check_never_starts_the_replacement() {
        let (engine, state, handle, _dir) = update_mock().await;
        state.lock().unwrap().hold = Some((
            "GET /v1.45/containers/cid-0001/json".to_owned(),
            std::time::Duration::from_millis(300),
        ));
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let (res, ()) = tokio::join!(
            engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
            cancel_when_seen(&state, "GET /v1.45/containers/cid-0001/json", &cancel),
        );
        let images_deleted = state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.starts_with("DELETE") && r.contains("/images/"))
            .count();
        assert_eq!(
            (
                res.map(|_| ()),
                requests_with(&state, "POST /v1.45/containers/cid-0001/start"),
                holder_of_name(&state),
                deleted_old(&state),
                images_deleted,
            ),
            (
                Err(ContainerError::Cancelled),
                0,
                (
                    vec!["cashpilot-sia-hostd".to_owned()],
                    Some((json!("old-1"), json!("running")))
                ),
                false,
                0,
            )
        );
        handle.abort();
    }

    /// A deploy cancelled while Docker stops or renames the old container, whose answer
    /// closes the connection, on an engine that takes no new connection from the cancel on.
    /// The put-back cannot run, so the deploy says what became of the old container: it
    /// is kept, stopped. A bare `Cancelled` would read as if the old one ran again.
    #[tokio::test]
    async fn cancelled_deploy_whose_put_back_fails_says_the_old_container_is_kept_stopped() {
        let mut got = Vec::new();
        let mut want = Vec::new();
        for step in ["/stop", "/rename"] {
            let (engine, state, handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.hold_after = Some((step.to_owned(), std::time::Duration::from_millis(300)));
                g.close_once = Some(step.to_owned());
            }
            let spec = update_spec();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let (res, ()) = tokio::join!(
                engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
                async {
                    cancel_when_seen(&state, step, &cancel).await;
                    state.lock().unwrap().refuse_connections = true;
                },
            );
            let closed = state.lock().unwrap().close_once.is_none();
            let outcome = match res.map(|_| ()) {
                Err(ContainerError::Failed(msg))
                    if msg.contains("The previous container is kept, with its data") =>
                {
                    "Failed: kept".to_owned()
                }
                other => format!("{other:?}"),
            };
            got.push((step, closed, outcome, deleted_old(&state)));
            want.push((step, true, "Failed: kept".to_owned(), false));
            handle.abort();
        }
        assert_eq!(got, want);
    }

    /// Answers that close the connection, with no cancel, do not fail a deploy: Go's
    /// pooled client goes on over a new connection (runtime.go:1486), and the session goes
    /// on over a new checked one. The update goes through and the old container goes.
    #[tokio::test]
    async fn closing_answers_without_a_cancel_do_not_fail_the_deploy() {
        let (engine, state, handle, _dir) = update_mock().await;
        state.lock().unwrap().close_once = Some("/containers/create".to_owned());
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let res = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await;
        assert!(res.is_ok(), "{:?}", res.err().map(|e| e.to_string()));
        assert!(
            state.lock().unwrap().close_once.is_none(),
            "the create answer closed the connection"
        );
        let (names, holder) = holder_of_name(&state);
        assert_eq!(names, vec!["cashpilot-sia-hostd".to_owned()]);
        let (id, status) = holder.unwrap();
        assert_ne!(id, json!("old-1"));
        assert_eq!(status, json!("running"));
        assert_eq!(requests_with(&state, "DELETE /v1.45/containers/old-1"), 1);
        handle.abort();
    }

    /// The same closing answers on an engine whose ID cannot be checked. Another engine at
    /// the same address could not be told apart from it, so the session never reconnects:
    /// the deploy fails and says so, and neither it nor the next recovery deletes the old
    /// container, which keeps its name once recovery has run.
    #[tokio::test]
    async fn closing_answers_on_an_unchecked_engine_fail_closed_and_keep_the_old_container() {
        let mut got = Vec::new();
        let mut want = Vec::new();
        for (step, cancelled) in [
            ("/stop", true),
            ("/rename", true),
            ("/containers/create", true),
            ("/containers/create", false),
        ] {
            let (engine, state, handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.unstable_id = true;
                g.close_once = Some(step.to_owned());
                if cancelled {
                    g.hold_after = Some((step.to_owned(), std::time::Duration::from_millis(300)));
                }
            }
            let mut spec = update_spec();
            spec.settle_seconds = 0;
            spec.expect_image = Some("sha256:new".to_owned());
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let res = if cancelled {
                let (res, ()) = tokio::join!(
                    engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
                    cancel_when_seen(&state, step, &cancel),
                );
                res
            } else {
                engine
                    .deploy(&held, &spec, open_gate(), &|_| {}, cancel)
                    .await
            };
            let closed = state.lock().unwrap().close_once.is_none();
            let s = engine.open_engine_session().await.unwrap();
            s.close().await;
            let recovered = recover(&engine, open_gate()).await.is_ok();
            let (_, holder) = holder_of_name(&state);
            got.push((
                step,
                cancelled,
                matches!(res, Err(ContainerError::Failed(_))),
                closed,
                recovered,
                holder.map(|(id, _)| id),
                deleted_old(&state),
            ));
            want.push((
                step,
                cancelled,
                true,
                true,
                true,
                Some(json!("old-1")),
                false,
            ));
            handle.abort();
        }
        assert_eq!(got, want);
    }

    /// D16. A stop Docker carried out but whose answer never came must not cost the
    /// deploy its engine connection. Go inspects after a failed stop, and puts the old
    /// container back, over its pooled client, so on a new connection (runtime.go:585-610,
    /// :323, setaside.go:267-296); a node that did stop is replaced. Without the redial
    /// both looks run on the cut-off pinned connection and the old container stays stopped.
    #[tokio::test]
    async fn cut_off_stop_still_checks_the_old_container_on_a_new_connection() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.stop_cut_once = true;
        }
        let spec = update_spec();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the deploy must not wait on the cut-off stop");
        assert!(res.is_ok(), "{:?}", res.err().map(|e| e.to_string()));
        let g = state.lock().unwrap();
        assert!(!g.stop_cut_once, "the stop was cut off");
        let new = g.containers.get("cashpilot-sia-hostd").unwrap();
        assert_ne!(new["Id"], json!("old-1"), "the replacement went ahead");
        assert_eq!(new["Status"], json!("running"));
        drop(g);
        handle.abort();
    }

    /// Go runtime.go:603-611: a deploy cancelled while the old container stops does not
    /// replace it. The old one keeps its name and runs again; nothing is renamed or created.
    #[tokio::test]
    async fn cancel_during_deploy_stop_puts_the_old_container_back() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.hold = Some(("/stop".to_owned(), std::time::Duration::from_millis(300)));
        }
        let spec = update_spec();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let (res, ()) = tokio::join!(
            engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
            cancel_when_seen(&state, "/stop", &cancel),
        );
        assert_eq!(
            res.map(|_| ()),
            Err(ContainerError::Cancelled),
            "a cancelled deploy says so"
        );
        assert_eq!(requests_with(&state, "/rename"), 0, "nothing set aside");
        assert_eq!(
            requests_with(&state, "/containers/create"),
            0,
            "no replacement made"
        );
        let g = state.lock().unwrap();
        assert_eq!(g.containers.len(), 1, "{:?}", g.containers.keys());
        let old = &g.containers["cashpilot-sia-hostd"];
        assert_eq!(old["Id"], json!("old-1"));
        assert_eq!(old["Status"], json!("running"), "the old one runs again");
        drop(g);
        handle.abort();
    }

    /// Go creates and starts on the deploy's ctx (runtime.go:652, :723): a cancel during
    /// the set-aside rename makes no replacement, and one during the create removes the
    /// new container before any start, and one during the start or the check period removes
    /// it after. Each way the old one runs again under its name and nothing old is deleted
    /// (rollBack, runtime.go:626-646; settle returns on the cancel, imageupdate.go:215-216,
    /// and the deploy rolls back, runtime.go:731-732).
    #[tokio::test]
    async fn cancel_during_rename_or_create_puts_the_old_container_back() {
        // (case, request held and for how long, request the cancel waits for, creates sent,
        // replacement starts sent). In the check period the cancel comes once the start is
        // answered and is taken after the start or after the first look. That hold is short
        // enough for every look to pass, so without the cancel the update would pass and
        // delete the old container.
        for (step, hold, hold_ms, cancel_on, creates, starts) in [
            ("/rename", "/rename", 300, "/rename", 0, 0),
            (
                "/containers/create",
                "/containers/create",
                300,
                "/containers/create",
                1,
                0,
            ),
            (
                "cid-0001/start",
                "cid-0001/start",
                300,
                "cid-0001/start",
                1,
                1,
            ),
            ("check period", "cid-0001/json", 100, "cid-0001/start", 1, 1),
        ] {
            let (engine, state, handle) = start_mock_daemon().await;
            let engine = engine.with_settle_timing(fast_timing());
            let dir = tempfile::tempdir().unwrap();
            engine.set_settling_dir(dir.path().to_path_buf());
            {
                let mut g = state.lock().unwrap();
                g.containers.insert(
                    "cashpilot-sia-hostd".to_owned(),
                    desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
                );
                g.image_id = Some("sha256:new".to_owned());
                g.hold = Some((hold.to_owned(), std::time::Duration::from_millis(hold_ms)));
            }
            let spec = update_spec();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let (res, ()) = tokio::join!(
                engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
                cancel_when_seen(&state, cancel_on, &cancel),
            );
            assert_eq!(res.map(|_| ()), Err(ContainerError::Cancelled), "{step}");
            assert_eq!(
                requests_with(&state, "/containers/create"),
                creates,
                "{step}: creates"
            );
            let g = state.lock().unwrap();
            assert_eq!(
                g.requests
                    .iter()
                    .filter(|r| r.contains("/start") && !r.contains("old-1"))
                    .count(),
                starts,
                "{step}: replacement starts: {:?}",
                g.requests
            );
            assert!(
                !g.requests
                    .iter()
                    .any(|r| r.starts_with("DELETE")
                        && (r.contains("old-1") || r.contains("/images/"))),
                "{step}: the old container or image was deleted: {:?}",
                g.requests
            );
            assert_eq!(g.containers.len(), 1, "{step}: {:?}", g.containers.keys());
            let old = &g.containers["cashpilot-sia-hostd"];
            assert_eq!(old["Id"], json!("old-1"), "{step}");
            assert_eq!(
                old["Status"],
                json!("running"),
                "{step}: the old one runs again"
            );
            drop(g);
            handle.abort();
        }
    }

    /// A cancel while Docker starts the replacement of an ordinary deploy, or while it
    /// answers a check-period look, on an engine whose ID cannot be checked and that takes
    /// no new connection from the cancel on. Docker carries the step out and answers late.
    /// The deploy waits for that answer, then undoes the replacement on the same live
    /// connection, which a cut-off request would have lost (Go
    /// rolls back, runtime.go:723-725, :731-732, :626-646): the old container runs again under
    /// its name, and a later recovery finds nothing to do and never deletes it.
    #[tokio::test]
    async fn cancel_during_a_held_start_or_look_puts_the_old_container_back_on_an_unchecked_engine()
    {
        let mut got = Vec::new();
        let mut want = Vec::new();
        for (step, settle_seconds, held_req) in [
            ("start", 0, "cid-0001/start"),
            ("check period", 1, "cid-0001/json"),
        ] {
            let (engine, state, handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.unstable_id = true;
                g.hold_after = Some((held_req.to_owned(), std::time::Duration::from_millis(300)));
            }
            let mut spec = update_spec();
            spec.settle_seconds = settle_seconds;
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let (res, ()) = tokio::join!(
                engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
                async {
                    cancel_when_seen(&state, held_req, &cancel).await;
                    state.lock().unwrap().refuse_connections = true;
                },
            );
            let after_deploy = (holder_of_name(&state), deleted_old(&state));
            state.lock().unwrap().refuse_connections = false;
            let note = recover(&engine, open_gate()).await;
            got.push((
                step,
                format!("{:?}", res.map(|_| ())),
                after_deploy,
                format!("{note:?}"),
                (holder_of_name(&state), deleted_old(&state)),
            ));
            let back = (
                (
                    vec!["cashpilot-sia-hostd".to_owned()],
                    Some((json!("old-1"), json!("running"))),
                ),
                false,
            );
            want.push((
                step,
                format!("{:?}", Err::<(), _>(ContainerError::Cancelled)),
                back.clone(),
                format!("{:?}", Ok::<_, ContainerError>((String::new(), false))),
                back,
            ));
            handle.abort();
        }
        assert_eq!(got, want);
    }

    /// A cancelled ordinary deploy whose undo cannot remove the replacement says so, and
    /// leaves the old container set aside with a mark. The next recovery then undoes the
    /// replacement and puts the old container back running; it never takes the replacement
    /// for a finished deploy and deletes the old one (Go keeps the mark of an undo that did
    /// not finish, runtime.go:707-718, and recovery reads it, setaside.go:156-178). Its note
    /// does not speak of a check period, which this deploy never had.
    #[tokio::test]
    async fn cancelled_deploy_whose_undo_fails_is_undone_by_recovery_not_deleted() {
        let (engine, state, handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.hold_after = Some((
                "cid-0001/start".to_owned(),
                std::time::Duration::from_millis(300),
            ));
            g.refuse_delete_once = Some("cid-0001".to_owned());
        }
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let (res, ()) = tokio::join!(
            engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
            cancel_when_seen(&state, "cid-0001/start", &cancel),
        );
        match res {
            Err(ContainerError::Failed(msg)) => {
                assert!(msg.contains("cashpilot-sia-hostd-replaced"), "{msg}")
            }
            other => panic!("the failed undo is not shown: {other:?}"),
        }
        assert!(
            state.lock().unwrap().refuse_delete_once.is_none(),
            "the removal was refused"
        );
        let note = recover(&engine, open_gate()).await;
        assert_eq!(
            (
                note.map(|(n, _)| n.contains("Undid") && !n.contains("check")),
                holder_of_name(&state),
                deleted_old(&state)
            ),
            (
                Ok(true),
                (
                    vec!["cashpilot-sia-hostd".to_owned()],
                    Some((json!("old-1"), json!("running")))
                ),
                false
            )
        );
        handle.abort();
    }

    /// A plain deploy whose start Docker carried out while its answer was lost, with a
    /// cancel pending and the replacement's removal refused. The old container stays set
    /// aside next to a running replacement, so the mark, written before the start, stays,
    /// and the next recovery undoes the replacement instead of deleting the old container
    /// (Go keeps the mark of an update it could not undo, runtime.go:707-718).
    #[tokio::test]
    async fn uncertain_start_whose_undo_fails_is_undone_by_recovery_not_deleted() {
        let (engine, state, handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.start_cut_once = true;
            g.refuse_delete_once = Some("cid-0001".to_owned());
        }
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let (res, ()) = tokio::join!(
            engine.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone()),
            cancel_when_seen(&state, "cid-0001/start", &cancel),
        );
        match res {
            Err(ContainerError::Failed(msg)) => {
                assert!(msg.contains("cashpilot-sia-hostd-replaced"), "{msg}")
            }
            other => panic!("the failed undo is not shown: {other:?}"),
        }
        {
            let g = state.lock().unwrap();
            assert!(!g.start_cut_once, "the start was not cut off");
            assert!(
                g.refuse_delete_once.is_none(),
                "the removal was not refused"
            );
        }
        let note = recover(&engine, open_gate()).await;
        assert_eq!(
            (
                note.map(|(n, _)| n.contains("Undid")),
                holder_of_name(&state),
                deleted_old(&state)
            ),
            (
                Ok(true),
                (
                    vec!["cashpilot-sia-hostd".to_owned()],
                    Some((json!("old-1"), json!("running")))
                ),
                false
            )
        );
        handle.abort();
    }

    /// The marks folder cannot be written during a plain deploy. The mark goes down before the
    /// old container is stopped, so the deploy fails before anything is changed, and the old
    /// one runs on.
    #[tokio::test]
    async fn mark_that_cannot_be_written_fails_the_deploy_before_the_stop() {
        let (engine, state, handle, dir) = update_mock().await;
        let blocked = dir.path().join("not-a-folder");
        std::fs::write(&blocked, b"").unwrap();
        let engine = DockerEngine::with_endpoint(engine.endpoint().unwrap(), engine.env);
        engine.set_settling_dir(blocked);
        let err = deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not-a-folder"), "{err}");
        assert_only_the_old_one(&state, "running");
        assert_eq!(requests_with(&state, "/containers/create"), 0);
        assert_eq!(requests_with(&state, "/old-1/"), 0, "not touched");
        handle.abort();
    }

    /// A bound removal whose connection the engine closes after the ownership look. Go's
    /// bound removal rides exactly one connection (runtime.Bound, bound.go:10-17; the
    /// session's client fails a redial, enginesession/session.go:42-45): another engine at
    /// the same address must never get the stop or the delete. Checked by its ID or not,
    /// the session never reconnects, so the removal fails and nothing is stopped or deleted.
    #[tokio::test]
    async fn bound_removal_never_reconnects_after_the_engine_closes_the_connection() {
        let mut got = Vec::new();
        for unstable in [false, true] {
            let (engine, state, handle) = start_mock_daemon().await;
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("pawns").unwrap();
            let cancel = CancellationToken::new();
            drop(deployed_pawns(&engine, &held, 1).await);
            let plan = engine
                .plan_removal("pawns", None, cancel.clone())
                .await
                .unwrap();
            state.lock().unwrap().unstable_id = unstable;
            let session = engine.open_session(cancel.clone()).await.unwrap();
            {
                let mut g = state.lock().unwrap();
                g.requests.clear();
                g.close_once = Some("GET /v1.45/containers/".to_owned());
            }
            let mut opts = RemoveOptions::default();
            opts.stop_timeout_secs = Some(10);
            let res = session.remove(&held, &plan, 1, opts, cancel).await;
            let g = state.lock().unwrap();
            got.push((
                unstable,
                res.is_err(),
                g.close_once.is_none(),
                g.requests
                    .iter()
                    .filter(|r| {
                        r.contains("/_ping") || r.contains("/stop") || r.starts_with("DELETE")
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
                g.containers.len(),
            ));
            drop(g);
            handle.abort();
        }
        assert_eq!(
            got,
            vec![
                (false, true, true, Vec::<String>::new(), 1),
                (true, true, true, Vec::<String>::new(), 1)
            ]
        );
    }

    /// Go Start, Stop and Restart pass ctx into each engine call (runtime.go:794-857,
    /// :943-957): a cancel while the session opens sends no start, stop or restart.
    #[tokio::test]
    async fn cancel_during_session_open_sends_no_start_stop_or_restart() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let _sess = deployed_pawns(&engine, &held, 1).await;
        for op in ["/start", "/stop", "/restart"] {
            {
                let mut g = state.lock().unwrap();
                g.requests.clear();
                g.hold = Some(("/_ping".to_owned(), std::time::Duration::from_millis(300)));
            }
            let cancel = CancellationToken::new();
            let call = async {
                match op {
                    "/start" => {
                        engine
                            .start(&held, "pawns", 1, open_gate(), cancel.clone())
                            .await
                    }
                    "/stop" => {
                        engine
                            .stop(&held, "pawns", 1, 10, QUIET, cancel.clone())
                            .await
                    }
                    _ => {
                        engine
                            .restart(&held, "pawns", 1, open_gate(), 10, cancel.clone())
                            .await
                    }
                }
            };
            let (res, ()) = tokio::join!(call, cancel_when_seen(&state, "/_ping", &cancel));
            assert_eq!(res, Err(ContainerError::Cancelled), "{op}");
            assert_eq!(requests_with(&state, op), 0, "{op} sent after the cancel");
        }
        handle.abort();
    }

    /// A failed stop whose look comes back without a State is not taken as stopped: Go
    /// refuses the replacement when the State is missing (runtime.go:602), and the old
    /// container keeps its name.
    #[tokio::test]
    async fn failed_stop_with_no_state_in_the_look_is_not_replaced() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.stop_cut_once = true;
            g.stop_hides_state_once = true;
        }
        let spec = update_spec();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the deploy must not wait on the cut-off stop");
        let err = res
            .expect_err("a look with no State proves nothing")
            .to_string();
        assert!(err.contains("was not replaced"), "{err}");
        let g = state.lock().unwrap();
        assert_eq!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
        assert_eq!(
            g.requests
                .iter()
                .filter(|r| r.contains("/containers/create"))
                .count(),
            0,
            "no replacement was created"
        );
        drop(g);
        handle.abort();
    }

    /// D16. A rename Docker carried out but whose answer never came: Go puts the old
    /// container back over its pooled client, so on a new connection (runtime.go:615-620,
    /// :323, setaside.go:267-296), and it runs again under its own name. Without the
    /// redial the put-back runs on the cut-off pinned connection and the old container
    /// stays set aside, stopped.
    #[tokio::test]
    async fn cut_off_rename_puts_the_old_container_back_on_a_new_connection() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.rename_cut_once = true;
        }
        let spec = update_spec();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the deploy must not wait on the cut-off rename")
        .unwrap_err()
        .to_string();
        assert!(err.contains("is running again"), "{err}");
        let g = state.lock().unwrap();
        assert!(!g.rename_cut_once, "the rename was cut off");
        let back = &g.containers["cashpilot-sia-hostd"];
        assert_eq!(back["Id"], json!("old-1"), "{:?}", g.containers.keys());
        assert_eq!(back["Status"], json!("running"));
        assert_eq!(g.containers.len(), 1, "{:?}", g.containers.keys());
        drop(g);
        handle.abort();
    }

    /// Docker made the replacement, then the create's connection dropped without an
    /// answer. Go looks at the name over its pooled client, so on a new connection
    /// (runtime.go:652-674, :323): the replacement goes and the old container runs again.
    /// The create is never sent twice. Without the redial the look fails, the replacement
    /// keeps the name and the old container stays set aside, stopped.
    #[tokio::test]
    async fn cut_off_create_removes_the_replacement_on_a_new_connection() {
        let (engine, state, handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:new".to_owned());
            g.create_cut_once = true;
        }
        let spec = update_spec();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            engine.deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new()),
        )
        .await
        .expect("the deploy must not wait on the cut-off create")
        .unwrap_err()
        .to_string();
        assert!(err.contains("is running again"), "{err}");
        let g = state.lock().unwrap();
        assert!(!g.create_cut_once, "the create was cut off");
        let back = &g.containers["cashpilot-sia-hostd"];
        assert_eq!(back["Id"], json!("old-1"), "{:?}", g.containers.keys());
        assert_eq!(back["Status"], json!("running"));
        assert_eq!(g.containers.len(), 1, "{:?}", g.containers.keys());
        drop(g);
        assert_eq!(
            requests_with(&state, "POST /v1.45/containers/create"),
            1,
            "the create is never sent again"
        );
        assert_eq!(requests_with(&state, "DELETE /v1.45/containers/cid-"), 1);
        handle.abort();
    }

    /// Go runtime.go:660-668: after a create without an answer, only positive evidence makes
    /// the holder of the name the replacement Docker made: a State that says it never started,
    /// an ID that is not the old one, the Desktop's own labels and this copy's service and
    /// instance. A create that Docker answered with an error made none. Any other holder stays,
    /// at this deploy and at the next one, which says so. Once the service is removed with its
    /// data kept, as that text says, a deploy works.
    #[tokio::test]
    async fn failed_create_leaves_a_holder_it_cannot_prove_alone() {
        let own = desktop_container("other-1", SIA, "sha256:new", "created");
        let mut foreign = own.clone();
        foreign["Labels"]["cashpilot.runtime"] = json!("worker");
        let mut stateless = own.clone();
        stateless["NoState"] = json!(true);
        let mut started = own.clone();
        started["Status"] = json!("exited");
        for (case, holder, lost) in [
            ("not the Desktop's", foreign, true),
            ("no State", stateless, true),
            ("it ran", started, true),
            ("Docker said no", own, false),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.create_makes = Some(holder);
                g.create_lost_reply = lost;
            }
            let both_stay = || {
                let g = state.lock().unwrap();
                assert_eq!(g.containers[SIA]["Id"], json!("other-1"), "{case}");
                let aside = &g.containers[&format!("{SIA}-replaced")];
                assert_eq!(aside["Id"], json!("old-1"), "{case}");
            };
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let text = if lost {
                "did not say which container it created"
            } else {
                "name is already in use"
            };
            let err = err.unwrap_err().to_string();
            assert!(err.contains(text), "{case}: {err}");
            both_stay();
            state.lock().unwrap().create_lost_reply = false;
            for _ in 0..2 {
                let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
                let err = err.unwrap_err().to_string();
                assert!(
                    err.contains("another container has that name now")
                        && err.contains("choose Remove for cashpilot-sia-hostd and keep its data"),
                    "{case}: {err}"
                );
                both_stay();
            }
            assert_eq!(requests_with(&state, "DELETE /"), 0, "{case}");
            assert!(engine.settling.pending(SIA), "{case}: the mark stays");
            if case == "not the Desktop's" {
                continue;
            }
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let plan = engine
                .plan_removal("sia-hostd", Some(&BTreeMap::new()), cancel.clone())
                .await
                .unwrap();
            engine
                .remove(&held, &plan, 1, RemoveOptions::default(), cancel)
                .await
                .unwrap();
            assert!(state.lock().unwrap().containers.is_empty(), "{case}");
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap();
            let g = state.lock().unwrap();
            assert_eq!(g.containers[SIA]["Status"], json!("running"), "{case}");
            assert_eq!(g.containers.len(), 1, "{case}");
            assert!(g.volumes_deleted.is_empty(), "{case}");
            assert!(!engine.settling.pending(SIA), "{case}");
        }
    }

    /// Go `withGPUHint` at create (runtime.go:673) and start (runtime.go:724), with
    /// Docker's own messages (Go gpu_test.go:447-466) and Go's English hint texts.
    #[tokio::test]
    async fn gpu_errors_at_create_and_start_carry_go_hints() {
        let (engine, state, handle) = start_mock_daemon().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("pawns").unwrap();
        let mut spec = DeploySpec::default();
        spec.slug = "pawns".to_owned();
        spec.image = "iproyal/pawns-cli:latest".to_owned();
        macro_rules! deploy_err {
            () => {
                engine
                    .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
                    .await
                    .unwrap_err()
                    .to_string()
            };
        }

        let nvidia = r#"could not select device driver "nvidia" with capabilities: [[gpu]]"#;
        state.lock().unwrap().create_error = Some(nvidia.to_owned());
        let hint = if cfg!(target_os = "macos") {
            "Docker on a Mac cannot pass an NVIDIA GPU into a container. Run this miner on a Linux or Windows computer with an NVIDIA GPU, for example as a CashPilot Club worker."
        } else {
            "This computer's Docker cannot pass NVIDIA GPUs into containers: the NVIDIA Container Toolkit is missing, or Docker was not restarted after it was installed. Install it (https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html), run `sudo nvidia-ctk runtime configure --runtime=docker && sudo systemctl restart docker` (on Windows, update the NVIDIA driver and Docker Desktop with the WSL 2 backend), then deploy again."
        };
        let err = deploy_err!();
        assert!(err.contains(&format!("{nvidia}. {hint}")), "{err}");
        state.lock().unwrap().create_error = None;

        let kfd = r#"error gathering device information while adding custom device "/dev/kfd": no such file or directory"#;
        state.lock().unwrap().start_error = Some(kfd.to_owned());
        let err = deploy_err!();
        assert!(
            err.contains(&format!(
                "{kfd}. /dev/kfd is missing on this computer: the ROCm driver (amdgpu with KFD) is not loaded"
            )),
            "{err}"
        );

        let node = r#"error gathering device information while adding custom device "/dev/dri/renderD128": no such file or directory"#;
        state.lock().unwrap().start_error = Some(node.to_owned());
        let err = deploy_err!();
        assert!(
            err.contains(&format!(
                "{node}. That render node is gone since CashPilot Club read it: a driver update or a reboot can number them again. Deploy again"
            )),
            "{err}"
        );

        // Any other start error is left as it is.
        state.lock().unwrap().start_error = Some("port is already allocated".to_owned());
        let err = deploy_err!();
        assert!(
            err.contains("port is already allocated") && !err.contains("CashPilot Club"),
            "{err}"
        );
        assert!(
            !state
                .lock()
                .unwrap()
                .containers
                .contains_key("cashpilot-pawns")
        );
        handle.abort();
    }

    /// Go runtime.go:435-437: the tag moved after the check, so nothing changes.
    #[tokio::test]
    async fn image_update_refuses_a_tag_that_moved() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
            );
            g.image_id = Some("sha256:newer".to_owned());
        }
        let mut spec = update_spec();
        spec.expect_image = Some("sha256:new".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("moved to another build"), "{err}");
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["Status"],
            json!("running")
        );
        handle.abort();
    }

    /// Go runtime.go:529-533: an update replaces only a copy that runs.
    #[tokio::test]
    async fn image_update_refuses_a_stopped_container() {
        let (engine, state, handle) = start_mock_daemon().await;
        state.lock().unwrap().containers.insert(
            "cashpilot-sia-hostd".to_owned(),
            desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "exited"),
        );
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(
                &held,
                &update_spec(),
                open_gate(),
                &|_| {},
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("is not running"), "{err}");
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["Id"],
            json!("old-1")
        );
        handle.abort();
    }

    /// Recover `sia-hostd` as the next deploy does.
    async fn recover(
        engine: &DockerEngine,
        gate: StartGate<'_>,
    ) -> Result<(String, bool), ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let (gated, cancel) = (gate.fence_network.is_some(), CancellationToken::new());
        let done = engine.recover_deploy(&held, "sia-hostd", SIA, gate, gated, cancel);
        match done.await? {
            Recovery::Stays { why, .. } => Err(ContainerError::Failed(why)),
            done => {
                let down = matches!(&done, Recovery::Undone(back) if back.stays_down());
                Ok((done.text(SIA), down))
            }
        }
    }

    /// The record of the deploy that [`set_aside`] leaves. `ran`: the old one ran before it.
    fn open_deploy(ran: bool) -> OpenDeploy {
        OpenDeploy {
            service: "sia-hostd".into(),
            old: "old-1".into(),
            started_at: if ran { STARTED.into() } else { String::new() },
            attempt: "attempt-1".into(),
            ..OpenDeploy::default()
        }
    }

    /// Go setaside.go:121-196 with an unchecked update (settling.go): the replacement goes,
    /// the old container comes back and runs. A replacement that the record does not name
    /// stays, and so does the old one. Without a record, a started replacement is kept and the
    /// leftover goes.
    #[tokio::test]
    async fn recovery_undoes_an_update_cut_off_in_its_check() {
        let (engine, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        let mut other = open_deploy(true);
        other.attempt = "another".into();
        for known in [false, true] {
            if known {
                engine.settling.write(SIA, &other).unwrap();
            } else {
                // As an earlier version writes it.
                std::fs::write(dir.path().join(SIA), b"").unwrap();
            }
            let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
            assert!(err.contains("kept"), "{err}");
            assert_eq!(state.lock().unwrap().containers.len(), 2);
            assert_eq!(requests_with(&state, "DELETE"), 0);
        }
        let mut open = open_deploy(true);
        open.shared = true;
        engine.settling.write(SIA, &open).unwrap();
        let (note, _) = recover(&engine, open_gate()).await.unwrap();
        assert!(note.contains("Undid the last deploy"), "{note}");
        assert_only_the_old_one(&state, "running");
        assert!(!engine.settling.pending(SIA), "the older note went too");

        set_aside(&state, "running");
        let (note, _) = recover(&engine, open_gate()).await.unwrap();
        assert!(note.contains("Removed"), "{note}");
        let g = state.lock().unwrap();
        assert_eq!(g.containers.len(), 1);
        assert_eq!(g.containers[SIA]["Id"], json!("new-1"));
    }

    /// The wish of the user cannot be added to the record of an unfinished deploy. What the user
    /// asked for is done all the same, and the user is told what an undo may do.
    #[tokio::test]
    async fn a_wish_that_cannot_be_noted_is_done_and_told() {
        for (what, ran, now, says) in [
            ("stop", true, "exited", "may start again"),
            // The start follows the undo, so the wish is done without a note.
            ("start", false, "running", ""),
        ] {
            let (engine, state, _handle, dir) = update_mock().await;
            set_aside(&state, if ran { "running" } else { "exited" });
            engine.settling.write(SIA, &open_deploy(ran)).unwrap();
            // A new record is written beside the old one first, and a folder is in its place.
            let folder = dir.path().join(endpoint_key(&engine));
            std::fs::create_dir(folder.join(format!("{SIA}+new"))).unwrap();
            by_hand(&engine, what, 1, open_gate()).await.unwrap();
            assert_eq!(state.lock().unwrap().containers[SIA]["Status"], now);
            let said = engine.take_warnings();
            assert_eq!(said.len(), usize::from(!says.is_empty()), "{said:?}");
            assert!(said.join("").contains(says), "{what}: {said:?}");
            assert_eq!(requests_with(&state, "/new-1/start"), 0, "{what}");
        }
    }

    /// The user stops a service whose deploy did not finish, and the note cannot be saved. The
    /// undo that comes in the next round of the guard does not start the old container.
    #[tokio::test]
    async fn a_stop_that_cannot_be_noted_is_kept_by_the_undo() {
        let (engine, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        let session = engine.open_engine_session().await.unwrap();
        let notes = engine
            .notes(&session, &CancellationToken::new())
            .await
            .unwrap();
        engine.settling.write(SIA, &open_deploy(true)).unwrap();
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir(folder.join(format!("{SIA}+new"))).unwrap();
        let note = StopNote {
            mark_stopped: &|_, _| Ok(true),
            gated: false,
            container: None,
        };
        api::not_wanted_by_user(&session, "sia-hostd", SIA, note, notes.all()).await;
        assert_eq!(engine.take_warnings().len(), 1);
        recover(&engine, open_gate()).await.unwrap();
        assert_eq!(ids(&state)[SIA], "old-1");
        assert_eq!(requests_with(&state, "/start"), 0);
        // A new deploy is about the new wish.
        std::fs::remove_dir(folder.join(format!("{SIA}+new"))).unwrap();
        engine.settling.write(SIA, &open_deploy(true)).unwrap();
        let Unfinished::Open(open) = engine.settling.unfinished(SIA) else {
            panic!("no note");
        };
        assert_eq!(open.started_at, STARTED);
    }

    /// The user stops a service after a deploy that did not finish, and the note cannot be
    /// saved. A later pass saves it, so the stop also counts after the next start of the app. Two
    /// kinds of note: one of this version, and the empty one of 2.x. Without a stop the old one
    /// runs again.
    #[tokio::test]
    async fn a_stop_that_was_not_noted_counts_after_the_next_start_too() {
        for of_2x in [false, true] {
            for (stop, blocked) in [(false, false), (true, false), (true, true)] {
                let case = format!("{of_2x} {stop} {blocked}");
                let (engine, state, _handle, dir) = update_mock().await;
                let (old, name) = ("old-1", "cashpilot-sia-hostd-replaced");
                let old = desktop_container(old, name, "sha256:old", "exited");
                state.lock().unwrap().containers = BTreeMap::from([(name.to_owned(), old)]);
                // The engine has a name by its first answer.
                engine.open_engine_session().await.unwrap().close().await;
                if of_2x {
                    std::fs::write(dir.path().join(SIA), "").unwrap();
                } else {
                    engine.settling.write(SIA, &open_deploy(true)).unwrap();
                }
                let folder = dir.path().join(endpoint_key(&engine));
                std::fs::create_dir_all(&folder).unwrap();
                let in_the_way = folder.join(format!("{SIA}+new"));
                if blocked {
                    std::fs::create_dir(&in_the_way).unwrap();
                }
                if stop {
                    let session = engine.open_engine_session().await.unwrap();
                    let cancel = CancellationToken::new();
                    let notes = engine.notes(&session, &cancel).await.unwrap();
                    let note = StopNote {
                        mark_stopped: &|_, _| Ok(true),
                        gated: false,
                        container: None,
                    };
                    api::not_wanted_by_user(&session, "sia-hostd", SIA, note, notes.all()).await;
                    assert_eq!(engine.take_warnings().len(), usize::from(blocked), "{case}");
                }
                if blocked {
                    std::fs::remove_dir(&in_the_way).unwrap();
                    let unsaved = vec![("sia-hostd".to_owned(), SIA.to_owned())];
                    assert_eq!(engine.settling.unsaved_stops(), unsaved, "{case}");
                    engine.settling.save_stop(SIA);
                }
                assert!(engine.settling.unsaved_stops().is_empty(), "{case}");

                let again =
                    DockerEngine::with_endpoint(engine.endpoint().unwrap(), ResolveEnv::default());
                again.set_settling_dir(dir.path().to_path_buf());
                recover(&again, open_gate()).await.unwrap();
                let status = if stop { "exited" } else { "running" };
                assert_only_the_old_one(&state, status);
                assert!(!again.settling.pending(SIA), "{case}");
                assert!(!dir.path().join(SIA).exists(), "{case}");
            }
        }
    }

    /// The empty note of 2.x whose stop cannot be saved: the undo of this run of the app knows it.
    #[tokio::test]
    async fn a_stop_after_a_deploy_of_2x_is_kept_by_the_undo() {
        let (engine, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        state.lock().unwrap().containers.remove(SIA);
        std::fs::write(dir.path().join(SIA), "").unwrap();
        engine.open_engine_session().await.unwrap().close().await;
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir_all(folder.join(format!("{SIA}+new"))).unwrap();
        // Nothing has its name, and the user means the service all the same.
        let _ = by_hand(&engine, "stop", 1, open_gate()).await;
        assert_eq!(engine.take_warnings().len(), 1);
        std::fs::remove_dir(folder.join(format!("{SIA}+new"))).unwrap();
        recover(&engine, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "exited");
    }

    /// A stop that was not saved is about its deploy only: a newer one, or none, is left alone.
    #[tokio::test]
    async fn a_late_save_of_a_stop_changes_no_newer_note() {
        for newer in [false, true] {
            let (engine, _state, _handle, dir) = update_mock().await;
            engine.open_engine_session().await.unwrap().close().await;
            engine.settling.write(SIA, &open_deploy(true)).unwrap();
            let folder = dir.path().join(endpoint_key(&engine));
            let in_the_way = folder.join(format!("{SIA}+new"));
            std::fs::create_dir(&in_the_way).unwrap();
            let stop = engine.settling.stop_wanted(SIA, open_deploy(true));
            stop.unwrap_err();
            std::fs::remove_dir(&in_the_way).unwrap();
            // As the other process does it, which does not tell this one.
            let mut now = open_deploy(true);
            now.attempt = "attempt-2".into();
            if newer {
                let text = serde_json::to_string(&now).unwrap();
                std::fs::write(folder.join(SIA), text).unwrap();
            } else {
                std::fs::remove_file(folder.join(SIA)).unwrap();
            }
            engine.settling.save_stop(SIA);
            let note = engine.settling.unfinished(SIA);
            let left = if newer {
                Unfinished::Open(now)
            } else {
                Unfinished::No
            };
            assert_eq!(note, left);
            assert!(engine.settling.unsaved_stops().is_empty());
        }
    }

    /// The note of a deploy gets into its folder, and only then the write fails. Nothing was done
    /// to the container yet, so no undo may stop it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_note_whose_write_failed_late_is_taken_away_again() {
        use std::os::unix::fs::PermissionsExt;
        let (engine, state, direct, dir) = direct_mock("running").await;
        engine.open_engine_session().await.unwrap().close().await;
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir_all(&folder).unwrap();
        // Files come and go in it, and it cannot be opened to be made safe.
        let may = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        may(0o300);
        let done = deploy_gated(&engine, &direct_spec(1), direct.gate()).await;
        may(0o700);
        done.unwrap_err();
        assert_eq!(requests_with(&state, "/stop"), 0);
        assert!(!engine.settling.pending(SIA));
    }

    /// The old container of a deploy that did not finish, set aside and down, and a container
    /// `new-1` with this status under its name.
    fn set_aside(state: &Arc<Mutex<MockDaemonState>>, holder: &str) {
        let aside = format!("{SIA}-replaced");
        let mut new = desktop_container("new-1", SIA, "sha256:new", holder);
        new["Labels"][LABEL_ATTEMPT] = json!("attempt-1");
        let old = desktop_container("old-1", &aside, "sha256:old", "exited");
        let mut g = state.lock().unwrap();
        g.containers = BTreeMap::from([(aside, old), (SIA.to_owned(), new)]);
    }

    /// A record that cannot be read says only that a deploy did not finish. While the old
    /// container is still set aside, a deploy changes nothing and says why.
    #[tokio::test]
    async fn a_record_that_cannot_be_read_proves_nothing() {
        for mark in ["{\"id\":\"old-1\"}", "half a rec", "cannot be read"] {
            let (engine, state, _handle, dir) = update_mock().await;
            let folder = dir.path().join(endpoint_key(&engine));
            std::fs::create_dir(&folder).unwrap();
            let file = folder.join(SIA);
            if mark == "cannot be read" {
                std::fs::create_dir(&file).unwrap();
            } else {
                std::fs::write(&file, mark).unwrap();
            }
            set_aside(&state, "running");
            let before = holder_of_name(&state);
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert_eq!(holder_of_name(&state), before, "{mark}");
            for never in ["DELETE", "/stop", "/start", "/rename", "/containers/create"] {
                assert_eq!(requests_with(&state, never), 0, "{mark}: {never}");
            }
            assert!(engine.settling.pending(SIA), "{mark}");
        }
    }

    /// The old container goes only when Docker says that its replacement started.
    #[tokio::test]
    async fn an_old_container_stays_while_the_state_of_its_replacement_is_not_known() {
        for no_state in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            set_aside(&state, "");
            state.lock().unwrap().containers.get_mut(SIA).unwrap()["NoState"] = json!(no_state);
            let err = deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("did not say enough"), "{err}");
            assert_eq!(state.lock().unwrap().containers.len(), 2);
            assert_eq!(requests_with(&state, "DELETE"), 0);
        }
    }

    /// A deploy replaces a container only when Docker says whether it runs. Otherwise nothing
    /// is changed and nothing is noted.
    #[tokio::test]
    async fn a_container_whose_state_is_not_known_is_not_replaced() {
        for (status, missing) in [
            ("running", "NoState"),
            ("exited", "NoState"),
            ("exited", "NoRunning"),
            ("", ""),
            ("removing", ""),
            ("a new word", ""),
        ] {
            let (engine, state, _handle, dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                let old = g.containers.get_mut(SIA).unwrap();
                old["Status"] = json!(status);
                old[missing] = json!(true);
            }
            let err = deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err()
                .to_string();
            let case = format!("{status:?}, {missing}");
            assert!(err.contains("did not say enough"), "{case}: {err}");
            assert_only_the_old_one(&state, status);
            for never in ["/stop", "/start", "/rename", "/containers/create"] {
                assert_eq!(requests_with(&state, never), 0, "{case}: {never}");
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{case}");
        }
    }

    /// Once the note says that the deploy is done, nothing undoes it or makes it fail. What could
    /// not be cleaned up is told once, and the next pass does it.
    #[tokio::test]
    async fn a_deploy_whose_replacement_runs_is_done() {
        for (record_stays, old_stays) in [(true, false), (false, true), (true, true)] {
            let (engine, state, _handle, dir) = update_mock().await;
            let file = dir.path().join(endpoint_key(&engine)).join(SIA);
            let kept = Arc::new(Mutex::new(Vec::new()));
            {
                let (file, kept) = (file.clone(), Arc::clone(&kept));
                state.lock().unwrap().once = Some((
                    "DELETE /v1.45/containers/old-1".into(),
                    Box::new(move |g| {
                        if record_stays {
                            // A folder is not removed like a file.
                            *kept.lock().unwrap() = std::fs::read(&file).unwrap();
                            std::fs::remove_file(&file).unwrap();
                            std::fs::create_dir(&file).unwrap();
                        }
                        g.refuse_delete_once = old_stays.then(|| "old-1".into());
                    }),
                ));
            }
            let case = format!("record {record_stays}, old {old_stays}");
            let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            assert_eq!(done.unwrap().container_id, "cid-0001", "{case}");
            let said = engine.take_warnings();
            assert_eq!(said.len(), 1, "{case}: {said:?}");
            assert_eq!(said[0].contains("-replaced"), old_stays, "{said:?}");
            assert_eq!(said[0].contains("The note about the deploy of"), !old_stays);
            assert!(engine.take_warnings().is_empty(), "{case}: told once");
            if record_stays {
                std::fs::remove_dir(&file).unwrap();
                std::fs::write(&file, &*kept.lock().unwrap()).unwrap();
            }
            assert!(engine.settling.pending(SIA), "{case}");
            assert_eq!(recover(&engine, open_gate()).await.unwrap().0, "", "{case}");
            assert!(!engine.settling.pending(SIA), "{case}");
            let g = state.lock().unwrap();
            assert_eq!(g.containers.len(), 1, "{case}");
            assert_eq!(g.containers[SIA]["Id"], json!("cid-0001"), "{case}");
            assert_eq!(g.containers[SIA]["Status"], json!("running"), "{case}");
        }
    }

    /// "Done" cannot be written. The note still says that the deploy is open: it is undone at
    /// once. The note cannot be read: nothing more is changed, and the deploy failed.
    #[tokio::test]
    async fn a_deploy_that_cannot_be_noted_as_done_has_failed() {
        for readable in [true, false] {
            let (engine, state, _handle, dir) = update_mock().await;
            let file = dir.path().join(endpoint_key(&engine)).join(SIA);
            state.lock().unwrap().once = Some((
                "/cid-0001/start".into(),
                Box::new(move |_| {
                    if readable {
                        // A new note is written beside the old one first.
                        std::fs::create_dir(file.with_file_name(format!("{SIA}+new"))).unwrap();
                    } else {
                        std::fs::remove_file(&file).unwrap();
                        std::fs::create_dir(&file).unwrap();
                    }
                }),
            ));
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let err = err.unwrap_err().to_string();
            assert!(err.contains("could not be saved"), "{err}");
            if readable {
                assert_only_the_old_one(&state, "running");
                assert_eq!(state.lock().unwrap().most_running, 1);
                assert!(!engine.settling.pending(SIA));
            } else {
                assert!(err.contains("but that could not be noted"), "{err}");
                assert_eq!(state.lock().unwrap().containers.len(), 2);
                assert_eq!(requests_with(&state, "DELETE"), 0);
            }
        }
    }

    /// A note of this Docker that cannot be read stops each deploy before it changes anything,
    /// also a first one, and the user is told which file it is. A removal ends it.
    #[tokio::test]
    async fn a_record_that_cannot_be_read_ends_with_a_removal() {
        for replaces in [false, true] {
            let (engine, state, _handle, dir) = update_mock().await;
            let folder = dir.path().join(endpoint_key(&engine));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(SIA), "half a rec").unwrap();
            if !replaces {
                state.lock().unwrap().containers.clear();
            }
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let err = err.unwrap_err().to_string();
            let file = folder.join(SIA).display().to_string();
            assert!(err.contains(&file), "{err}");
            assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
            remove_by_user(&engine).await.unwrap();
            assert!(!engine.settling.pending(SIA));
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap();
        }
    }

    /// Only the sign of a deploy that did not finish is there, as an earlier version leaves it.
    /// What is not known keeps it: what the container that was set aside is, or a container of
    /// another service under the name.
    #[tokio::test]
    async fn a_mark_stays_while_its_containers_are_not_known() {
        for case in ["no labels", "no service", "another service"] {
            let (engine, state, _handle, dir) = update_mock().await;
            set_aside(&state, "running");
            {
                let mut g = state.lock().unwrap();
                let aside = format!("{SIA}-replaced");
                match case {
                    "no labels" => g.containers.get_mut(&aside).unwrap()["Labels"] = json!({}),
                    "no service" => drop(
                        g.containers.get_mut(&aside).unwrap()["Labels"]
                            .as_object_mut()
                            .unwrap()
                            .remove("cashpilot.service"),
                    ),
                    _ => {
                        g.containers.get_mut(SIA).unwrap()["Labels"]["cashpilot.service"] =
                            json!("another");
                    }
                }
            }
            std::fs::write(dir.path().join(SIA), b"").unwrap();
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert!(dir.path().join(SIA).exists(), "{case}");
            assert_eq!(requests_with(&state, "DELETE"), 0, "{case}");
            assert_eq!(state.lock().unwrap().containers.len(), 2, "{case}");
        }
    }

    /// The mark is there before the old container is stopped or renamed, and says whether it
    /// ran. Recovery starts it again only then.
    #[tokio::test]
    async fn an_undone_deploy_starts_the_old_container_only_if_it_ran() {
        for (was, first, after) in [
            ("running", "/stop", "running"),
            ("exited", "/rename", "exited"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let seen = Arc::new(Mutex::new(Unfinished::No));
            {
                let (open, seen) = (engine.open_deploys(), Arc::clone(&seen));
                let mut g = state.lock().unwrap();
                g.containers.get_mut(SIA).unwrap()["Status"] = json!(was);
                g.once = Some((
                    format!("/old-1{first}"),
                    Box::new(move |g| {
                        *seen.lock().unwrap() = open.unfinished(SIA);
                        g.start_error = Some("port in use".into());
                        g.refuse_delete_once = Some("cid-0001".into());
                    }),
                ));
            }
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            let mark = engine.settling.unfinished(SIA);
            let Unfinished::Open(open) = &mark else {
                panic!("{was}: {mark:?}");
            };
            let started_at = if was == "running" { STARTED } else { "" };
            assert_eq!((&*open.old, &*open.started_at), ("old-1", started_at));
            {
                let mut g = state.lock().unwrap();
                assert_eq!(g.containers[SIA]["Labels"][LABEL_ATTEMPT], open.attempt);
                g.start_error = None;
            }
            assert_eq!(*seen.lock().unwrap(), mark, "written once");

            let (note, kept) = recover(&engine, open_gate()).await.unwrap();
            assert_only_the_old_one(&state, after);
            assert_eq!(note.contains("is stopped, as it was"), was == "exited");
            assert!(!kept, "nothing keeps it from its start");
        }
    }

    /// Go List and copiesWith drop a set-aside copy while its own copy exists
    /// (runtime.go:1257, copies.go:130, setaside.go:249-262); left alone it is the service.
    #[tokio::test]
    async fn listing_hides_a_set_aside_copy_while_its_own_copy_exists() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.containers.clear();
            g.containers.insert(
                "cashpilot-sia-hostd-replaced".to_owned(),
                desktop_container(
                    "old-1",
                    "cashpilot-sia-hostd-replaced",
                    "sha256:old",
                    "exited",
                ),
            );
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("new-1", "cashpilot-sia-hostd", "sha256:new", "running"),
            );
            // The name that a link gives is not the name of the container.
            g.containers.get_mut("cashpilot-sia-hostd").unwrap()["Link"] = json!("/db/earner");
        }
        let session = engine.open_engine_session().await.unwrap();
        let listed = api::list_managed_containers(&session).await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|c| c.container_id.as_str()).collect();
        assert_eq!(ids, vec!["new-1"]);
        assert_eq!(listed[0].name, "cashpilot-sia-hostd");

        state
            .lock()
            .unwrap()
            .containers
            .remove("cashpilot-sia-hostd");
        let listed = api::list_managed_containers(&session).await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|c| c.container_id.as_str()).collect();
        assert_eq!(ids, vec!["old-1"]);
        session.close().await;
        handle.abort();
    }

    /// Go checkRuntime (runtime.go:1787-1804): a daemon that does not list its runtimes is
    /// refused before the running container is touched.
    #[tokio::test]
    async fn runtime_hint_with_unknown_runtimes_is_refused() {
        let (engine, state, handle) = start_mock_daemon().await;
        state.lock().unwrap().containers.insert(
            "cashpilot-sia-hostd".to_owned(),
            desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
        );
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        spec.labels
            .insert(LABEL_RUNTIME_HINT.to_owned(), "sysbox-runc".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("did not say which runtimes it has"),
            "{err}"
        );
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["Status"],
            json!("running")
        );
        handle.abort();
    }

    /// Go isolate (lanfence.go:1283-1289): a fenced container resolves through public DNS,
    /// and its inspect reports the network mode for onlyOnFence.
    #[tokio::test]
    async fn fenced_deploy_sets_public_dns_and_reports_network_mode() {
        let (engine, state, handle) = start_mock_daemon().await;
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        spec.network = Some(FENCE_NETWORK.to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            state.lock().unwrap().containers["cashpilot-sia-hostd"]["HostConfig"]["Dns"],
            json!(["1.1.1.1", "9.9.9.9"])
        );
        let details = engine
            .inspect("sia-hostd", 1, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            details
                .labels
                .get(LABEL_NETWORK_MODE_HINT)
                .map(String::as_str),
            Some(FENCE_NETWORK)
        );
        handle.abort();
    }

    /// Go runtime.go:1061-1070: removing a service takes its set-aside leftover too.
    #[tokio::test]
    async fn remove_takes_the_set_aside_leftover() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(
                "cashpilot-sia-hostd".to_owned(),
                desktop_container("new-1", "cashpilot-sia-hostd", "sha256:new", "running"),
            );
            g.containers.insert(
                "cashpilot-sia-hostd-replaced".to_owned(),
                desktop_container(
                    "old-1",
                    "cashpilot-sia-hostd-replaced",
                    "sha256:old",
                    "exited",
                ),
            );
        }
        let cancel = CancellationToken::new();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let plan = engine
            .plan_removal("sia-hostd", None, cancel.clone())
            .await
            .unwrap();
        engine
            .remove(&held, &plan, 1, RemoveOptions::default(), cancel)
            .await
            .unwrap();
        assert!(state.lock().unwrap().containers.is_empty());
        handle.abort();
    }

    /// The BIP39 all-zero test phrase, built at run time so no fixture is shaped like a
    /// real recovery phrase.
    fn phrase() -> String {
        let mut words = vec!["abandon"; 11];
        words.push("about");
        words.join(" ")
    }

    /// A stand-in credential value, built at run time.
    fn sample(tag: &str) -> String {
        ["sample", tag, "value"].join("-")
    }

    fn sia_wallet_spec(mode: &str) -> DeploySpec {
        let mut spec = DeploySpec::default();
        spec.slug = "sia-hostd".to_owned();
        spec.image = "ghcr.io/siafoundation/hostd:2".to_owned();
        spec.mounts = vec![cashpilot_desktop_app::MountSpec {
            source: "sia-data".to_owned(),
            target: "/data".to_owned(),
            read_only: false,
            kind: "volume".to_owned(),
        }];
        spec.env
            .insert("HOSTD_API_PASSWORD".to_owned(), sample("hostd"));
        spec.labels.insert(
            LABEL_SEED_FILE_HINT.to_owned(),
            json!({"env_key": "HOSTD_WALLET_SEED", "path": "/data/hostd.yml", "key": "recoveryPhrase", "words": 12,
                "generate": ["seed"], "chain": "sia",
                "phrase_pattern": "(?m)^Recovery Phrase: ([a-z]+(?: [a-z]+){11})$",
                "address_pattern": "(?m)^Address ([0-9a-f]{76})$"})
                .to_string(),
        );
        spec.labels
            .insert(LABEL_WALLET_MODE_HINT.to_owned(), mode.to_owned());
        spec
    }

    /// M13 (Go prepareWallet, seedfile.go:220-360): a node that ran with its seed in the
    /// env has it moved into the data volume's file, and the new container gets no seed
    /// variable and no reserved key.
    #[tokio::test]
    async fn wallet_seed_moves_from_env_into_the_volume_file() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut old =
                desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running");
            old["Env"] = json!([
                format!("HOSTD_WALLET_SEED={}", phrase()),
                format!("HOSTD_API_PASSWORD={}", sample("hostd"))
            ]);
            state
                .lock()
                .unwrap()
                .containers
                .insert("cashpilot-sia-hostd".to_owned(), old);
        }
        let mut spec = sia_wallet_spec("keep");
        spec.env.insert("HOSTD_WALLET_SEED".to_owned(), phrase());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let done = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let wallet = done.wallet.unwrap();
        assert!(wallet.created && wallet.migrated && !wallet.generated);
        assert_eq!(wallet.address.len(), 76);
        let g = state.lock().unwrap();
        let file = String::from_utf8(g.files["/data/hostd.yml"].clone()).unwrap();
        assert_eq!(file.trim(), format!("recoveryPhrase: {}", phrase()));
        let new = &g.containers["cashpilot-sia-hostd"];
        let env = new["Env"].to_string();
        assert!(!env.contains("HOSTD_WALLET_SEED"), "{env}");
        assert!(!env.contains("CASHPILOT_INTERNAL"), "{env}");
        assert!(!env.contains("abandon"), "{env}");
        assert!(
            !g.containers.contains_key("cashpilot-sia-hostd-wallet"),
            "the helper is removed"
        );
        drop(g);
        handle.abort();
    }

    /// M13 (Go seedfile.go:300-320): keep with no wallet anywhere refuses before the
    /// running container is touched.
    #[tokio::test]
    async fn wallet_keep_without_any_wallet_refuses_untouched() {
        let (engine, state, handle) = start_mock_daemon().await;
        state.lock().unwrap().containers.insert(
            "cashpilot-sia-hostd".to_owned(),
            desktop_container("old-1", "cashpilot-sia-hostd", "sha256:old", "running"),
        );
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(
                &held,
                &sia_wallet_spec("keep"),
                open_gate(),
                &|_| {},
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("has no wallet yet"), "{err}");
        let g = state.lock().unwrap();
        assert_eq!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
        assert_eq!(
            g.containers["cashpilot-sia-hostd"]["Status"],
            json!("running")
        );
        assert!(g.files.is_empty());
        drop(g);
        handle.abort();
    }

    /// M13 (Go undoWallet, runtime.go:776-790): a pasted wallet written for a deploy that
    /// then fails is taken back out of the file.
    #[tokio::test]
    async fn wallet_import_is_undone_when_the_deploy_fails() {
        let (engine, state, handle) = start_mock_daemon().await;
        let mut spec = sia_wallet_spec("import");
        spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
        state.lock().unwrap().fail_create_named = Some("cashpilot-sia-hostd".to_owned());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("injected create failure"), "{err}");
        let g = state.lock().unwrap();
        let file = String::from_utf8(g.files["/data/hostd.yml"].clone()).unwrap();
        assert!(
            !file.contains("abandon"),
            "the pasted wallet was taken back: {file}"
        );
        drop(g);
        handle.abort();
    }

    /// The config file of a node keeps its settings, their text and its comments when it gets a
    /// wallet. It then belongs to root, which the node runs as, and only root can read it. When
    /// the deploy fails, the file is as it was, its mode and its owner too.
    #[tokio::test]
    async fn a_wallet_leaves_the_other_settings_of_the_node_as_they_are() {
        const FILE: &str = "/data/hostd.yml";
        let before = "# My node\nname: attic  # the old laptop\n\nstorage:\n  mode: 0644\n  volumes:\n  - /storage\nautoOpen: yes\n";
        for (fails, mode, mode_after) in [
            (false, 0o644, 0o600),
            (false, 0o600, 0o600),
            (false, 0o400, 0o400),
            // The node could not read these before.
            (false, 0o200, 0o600),
            (false, 0o040, 0o400),
            (false, 0o000, 0o400),
            (true, 0o644, 0o644),
            (true, 0o200, 0o200),
        ] {
            let owner = wallet::FileOwner {
                mode,
                uid: 1000,
                gid: 1001,
            };
            let (engine, state, handle) = start_mock_daemon().await;
            {
                let mut g = state.lock().unwrap();
                g.files.insert(FILE.to_owned(), before.into());
                g.owners.insert(FILE.to_owned(), owner);
                g.fail_create_named = fails.then(|| SIA.to_owned());
            }
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let done = engine
                .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
                .await;
            let want = if fails {
                assert!(done.is_err());
                before.to_owned()
            } else {
                assert!(done.unwrap().wallet.unwrap().created);
                format!("{before}recoveryPhrase: {}\n", phrase())
            };
            let g = state.lock().unwrap();
            assert_eq!(String::from_utf8_lossy(&g.files[FILE]), want);
            let (uid, gid) = if fails { (1000, 1001) } else { (0, 0) };
            let after = wallet::FileOwner {
                mode: mode_after,
                uid,
                gid,
            };
            assert_eq!(g.owners[FILE], after, "{mode:o}");
            drop(g);
            handle.abort();
        }
    }

    /// With its wallet, the config file can be as large as the largest one that is read back. One
    /// byte more, and it stays as it is.
    #[tokio::test]
    async fn a_wallet_is_added_only_when_the_whole_file_can_be_read_back() {
        const FILE: &str = "/data/hostd.yml";
        const LARGEST: usize = 64 << 10;
        let line = format!("recoveryPhrase: {}\n", phrase());
        for size in [LARGEST, LARGEST + 1] {
            let start = "name: attic\n#";
            let rest = size - line.len() - start.len() - 1;
            let before = format!("{start}{}\n", "x".repeat(rest));
            let (engine, state, handle) = start_mock_daemon().await;
            state
                .lock()
                .unwrap()
                .files
                .insert(FILE.to_owned(), before.clone().into());
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let done = engine
                .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
                .await;
            let g = state.lock().unwrap();
            let after = String::from_utf8_lossy(&g.files[FILE]);
            let puts = g.requests.iter().filter(|r| r.starts_with("PUT ")).count();
            if size == LARGEST {
                assert!(done.unwrap().wallet.unwrap().created);
                assert_eq!(after.len(), LARGEST);
                assert!(after == format!("{before}{line}"), "other text");
            } else {
                let why = done.unwrap_err().to_string();
                assert!(why.contains("larger than CashPilot Club can read"), "{why}");
                assert!(why.contains("Nothing was deployed."), "{why}");
                assert!(after == before, "the file was changed");
                assert_eq!(puts, 0);
                assert!(!g.containers.contains_key(SIA));
            }
            drop(g);
            handle.abort();
        }
    }

    /// One deploy with a new wallet. `None`: it is done and the wallet is in its file. Otherwise why
    /// it was refused, and then nothing was written and there is no container.
    async fn new_wallet(
        setting: Option<&str>,
        image_user: &str,
        image_answer: Option<(StatusCode, Value)>,
    ) -> Option<String> {
        const FILE: &str = "/data/hostd.yml";
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.image_user = image_user.to_owned();
            g.image_answer = image_answer;
        }
        let mut spec = sia_wallet_spec("import");
        spec.user = setting.map(str::to_owned);
        spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let done = engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await;
        let g = state.lock().unwrap();
        let there = (g.files.contains_key(FILE), g.containers.contains_key(SIA));
        let puts = g.requests.iter().filter(|r| r.starts_with("PUT ")).count();
        let refused = done.err().map(|e| e.to_string());
        if refused.is_some() {
            assert_eq!((there, puts), ((false, false), 0), "{refused:?}");
        } else {
            assert_eq!(there, (true, true));
            assert_eq!((g.owners[FILE].uid, g.owners[FILE].mode), (0, 0o600));
        }
        drop(g);
        handle.abort();
        refused
    }

    #[tokio::test]
    async fn the_user_of_the_service_decides_about_a_new_wallet_before_the_one_of_the_image() {
        assert_eq!(new_wallet(Some("0:0"), "1000", None).await, None);
        // Docker takes an empty setting for none, so the image decides.
        for (setting, image) in [(Some("1000"), "0:0"), (Some(""), "1000"), (None, "1000")] {
            let why = new_wallet(setting, image, None).await.unwrap();
            assert!(why.contains(cashpilot_wallet_seed::NOT_ROOT), "{why}");
        }
    }

    #[tokio::test]
    async fn only_a_node_that_runs_as_root_gets_a_new_wallet() {
        for user in ["root", "0", "0:0", "0:1000", ""] {
            assert_eq!(new_wallet(None, user, None).await, None, "{user:?}");
        }
        for user in ["1000", "1000:1000", "hostd"] {
            let why = new_wallet(None, user, None).await.unwrap();
            assert!(why.contains(cashpilot_wallet_seed::NOT_ROOT), "{why}");
        }
        // Docker 29 leaves the name out when it is empty.
        let unnamed = json!({"Id": "sha256:img1", "Config": {"Entrypoint": ["/app/run"]}});
        assert_eq!(
            new_wallet(None, "", Some((StatusCode::OK, unnamed))).await,
            None
        );
    }

    /// Nothing is written and no container is made in any of these ([`new_wallet`]).
    #[tokio::test]
    async fn an_image_that_cannot_be_read_gets_no_new_wallet() {
        let not_root = cashpilot_wallet_seed::NOT_ROOT;
        let said = |body: Value| Some((StatusCode::OK, body));
        // Docker describes the image, and nobody can say whom it runs as.
        for body in [
            json!({"Id": "sha256:img1"}),
            json!({"Id": "sha256:img1", "Config": null}),
            json!({"Id": "sha256:img1", "Config": {"User": 0}}),
        ] {
            for setting in [None, Some("")] {
                let why = new_wallet(setting, "", said(body.clone())).await.unwrap();
                assert!(why.contains(not_root), "{body}: {why}");
            }
        }
        // The image is not there, Docker has an error, or its answer is no description.
        for (status, body, text) in [
            (404, json!({"message": "No such image"}), "No such image"),
            (500, json!({"message": "busy"}), "busy"),
            (200, json!("nothing"), "invalid image inspect JSON"),
        ] {
            let answer = Some((StatusCode::from_u16(status).unwrap(), body));
            let why = new_wallet(None, "", answer).await.unwrap();
            assert!(why.contains(text) && !why.contains(not_root), "{why}");
        }
    }

    /// A service without a wallet gets the reason itself, and is still not deployed.
    #[tokio::test]
    async fn an_image_without_a_readable_user_stops_every_deploy() {
        for (body, text) in [
            (json!({"Id": "sha256:img1"}), "did not describe image"),
            (
                json!({"Id": "sha256:img1", "Config": {"User": 0}}),
                "is not a text",
            ),
        ] {
            let (engine, state, handle) = start_mock_daemon().await;
            state.lock().unwrap().image_answer = Some((StatusCode::OK, body));
            let mut spec = sia_wallet_spec("keep");
            spec.labels.clear();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let done = engine
                .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
                .await;
            let why = done.unwrap_err().to_string();
            assert!(why.contains(text), "{why}");
            assert!(!state.lock().unwrap().containers.contains_key(SIA));
            handle.abort();
        }
    }

    /// A wallet that is there already does not stop the deploy of a node that is not root.
    #[tokio::test]
    async fn a_node_that_is_not_root_keeps_the_wallet_it_has() {
        const FILE: &str = "/data/hostd.yml";
        let (engine, state, handle) = start_mock_daemon().await;
        let file = format!("recoveryPhrase: {}\n", phrase());
        {
            let mut g = state.lock().unwrap();
            g.image_user = "1000".to_owned();
            g.files.insert(FILE.to_owned(), file.clone().into());
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let spec = sia_wallet_spec("keep");
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
        let g = state.lock().unwrap();
        assert_eq!(String::from_utf8_lossy(&g.files[FILE]), file);
        assert!(g.containers.contains_key(SIA));
        drop(g);
        handle.abort();
    }

    /// What the image prints.
    fn wallet_output() -> String {
        let address = cashpilot_desktop_native::siaseed::address(&phrase()).unwrap();
        format!("Recovery Phrase: {}\nAddress {address}\n", phrase())
    }

    async fn deploy_wallet(
        engine: &DockerEngine,
        mode: &str,
        said: &Mutex<String>,
    ) -> Result<ContainerInfo, ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let progress = |line: &str| said.lock().unwrap().push_str(line);
        let spec = sia_wallet_spec(mode);
        let cancel = CancellationToken::new();
        let gate = open_gate();
        engine.deploy(&held, &spec, gate, &progress, cancel).await
    }

    /// Go `generateWallet` (seedfile.go:474-543): the image makes the wallet offline and without a
    /// volume, the words go into the file, and only a question for them gives them.
    #[tokio::test]
    async fn a_new_wallet_is_made_and_its_words_are_not_told() {
        let (engine, state, handle) = start_mock_daemon().await;
        state.lock().unwrap().wallet_output = wallet_output();
        let said = Mutex::new(String::new());
        let done = deploy_wallet(&engine, "generate", &said).await.unwrap();
        let wallet = done.wallet.clone().unwrap();
        assert!(wallet.created && wallet.generated && !wallet.migrated);
        let address = cashpilot_desktop_native::siaseed::address(&phrase()).unwrap();
        assert_eq!(wallet.address, address);
        let said = said.into_inner().unwrap();
        assert!(!format!("{done:?}{said}").contains("abandon"));
        {
            let g = state.lock().unwrap();
            let file = String::from_utf8(g.files["/data/hostd.yml"].clone()).unwrap();
            assert!(file.contains(&phrase()), "{file}");
            let names: Vec<_> = g.containers.keys().collect();
            assert_eq!(names, [SIA], "nothing that saw the words is left");
            assert!(!g.containers[SIA].to_string().contains("abandon"));
        }
        let file = WalletFile {
            service: "Sia",
            path: "/data/hostd.yml",
            key: "recoveryPhrase",
        };
        let read = || engine.read_wallet_words("sia-hostd", file, CancellationToken::new());
        let words = read().await.unwrap();
        assert!(!format!("{words:?}").contains("abandon"), "{words:?}");
        assert_eq!(words.reveal(), phrase());

        // The next deploy keeps it, and works out its address.
        let said = Mutex::new(String::new());
        let again = deploy_wallet(&engine, "generate", &said).await.unwrap();
        let kept = WalletReport {
            address,
            ..WalletReport::default()
        };
        assert_eq!(again.wallet, Some(kept));

        // No other container is read, and no file without words.
        state.lock().unwrap().files.clear();
        let e = read().await.unwrap_err().to_string();
        assert!(e.contains("Sia"), "{e}");
        let labels = |c: &mut Value| c["Labels"][LABEL_SERVICE] = json!("other");
        labels(state.lock().unwrap().containers.get_mut(SIA).unwrap());
        let e = read().await.unwrap_err().to_string();
        assert!(e.contains(SIA), "{e}");
        state.lock().unwrap().containers.clear();
        assert!(read().await.is_err());
        handle.abort();
    }

    /// The container that makes the wallet has no network, no volume and nothing it can keep.
    #[tokio::test]
    async fn a_new_wallet_is_made_offline() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.wallet_output = wallet_output();
            // So that it can be looked at.
            g.refuse_delete = Some("-wallet-new".to_owned());
        }
        let said = Mutex::new(String::new());
        let e = deploy_wallet(&engine, "generate", &said).await.unwrap_err();
        // Its log has the words, so the wallet is not used while it is there.
        assert!(!e.to_string().contains("abandon"), "{e}");
        let g = state.lock().unwrap();
        assert!(g.files.is_empty(), "{e}");
        assert!(!g.containers.contains_key(SIA));
        let made = &g.containers["cashpilot-sia-hostd-wallet-new"];
        assert_eq!(made["Cmd"], json!(["seed"]));
        assert_eq!(made["NetworkDisabled"], json!(true));
        let host = &made["HostConfig"];
        assert_eq!(host["NetworkMode"], json!("none"));
        assert_eq!(host["Tmpfs"], json!({"/data": "size=16m"}));
        assert_eq!(host["LogConfig"], json!({"Type": "json-file"}));
        assert!(host["Binds"].is_null());
        drop(g);
        handle.abort();
    }

    /// A wallet that nobody can read is none, and what the image printed is not repeated.
    #[tokio::test]
    async fn a_wallet_that_was_not_made_stops_the_deploy() {
        for (output, exit) in [
            (wallet_output(), 3),
            (wallet_output().replace("about", "abandon"), 0),
            (String::new(), 0),
            // A good address that is not the one of these words.
            (
                format!(
                    "Recovery Phrase: {}\nAddress {}\n",
                    phrase(),
                    "0a".repeat(38)
                ),
                0,
            ),
        ] {
            let (engine, state, handle) = start_mock_daemon().await;
            {
                let mut g = state.lock().unwrap();
                g.wallet_output = output;
                g.wallet_exit = exit;
            }
            let said = Mutex::new(String::new());
            let e = deploy_wallet(&engine, "generate", &said).await.unwrap_err();
            assert!(!e.to_string().contains("abandon"), "{e}");
            let g = state.lock().unwrap();
            assert!(g.files.is_empty() && g.containers.is_empty(), "{e}");
            drop(g);
            handle.abort();
        }
    }

    /// Nobody has seen the words of a new wallet whose deploy failed, so it goes again.
    #[tokio::test]
    async fn a_new_wallet_goes_when_its_deploy_fails() {
        let (engine, state, handle) = start_mock_daemon().await;
        {
            let mut g = state.lock().unwrap();
            g.wallet_output = wallet_output();
            g.fail_create_named = Some(SIA.to_owned());
        }
        let said = Mutex::new(String::new());
        let e = deploy_wallet(&engine, "generate", &said).await.unwrap_err();
        assert!(e.to_string().contains("injected create failure"), "{e}");
        let cancel = CancellationToken::new();
        assert!(!engine.deploy_is_open(SIA, cancel.clone()).await);
        let file = state.lock().unwrap().files["/data/hostd.yml"].clone();
        let file = String::from_utf8(file).unwrap();
        assert!(!file.contains("abandon"), "{file}");
        handle.abort();
        // Docker is gone: nobody knows.
        assert!(engine.deploy_is_open(SIA, cancel).await);
    }

    const SIA: &str = "cashpilot-sia-hostd";
    /// The stop of a container that nothing starts by itself.
    const QUIET: StopNote<'static> = StopNote {
        gated: false,
        mark_stopped: &|_, _| Ok(true),
        container: None,
    };

    /// A daemon with the old container of `sia-hostd` running, and a decision that allows
    /// direct starts so far.
    async fn direct_mock(
        old_status: &str,
    ) -> (
        DockerEngine,
        Arc<Mutex<MockDaemonState>>,
        Arc<FakeDirectStart>,
        tempfile::TempDir,
    ) {
        let (engine, state, _) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        engine.set_settling_dir(dir.path().to_path_buf());
        state.lock().unwrap().containers.insert(
            SIA.to_owned(),
            desktop_container("old-1", SIA, "sha256:old", old_status),
        );
        (engine, state, Arc::new(FakeDirectStart::default()), dir)
    }

    fn direct_spec(instance: u32) -> DeploySpec {
        let mut spec = update_spec();
        spec.settle_seconds = 0;
        spec.instance = instance;
        spec
    }

    async fn deploy_gated(
        engine: &DockerEngine,
        spec: &DeploySpec,
        gate: StartGate<'_>,
    ) -> Result<ContainerInfo, ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        engine
            .deploy(&held, spec, gate, &|_| {}, CancellationToken::new())
            .await
    }

    /// The old container alone, under its name, with this status, and no volume deleted.
    fn assert_only_the_old_one(state: &Arc<Mutex<MockDaemonState>>, status: &str) {
        let g = state.lock().unwrap();
        assert_eq!(g.containers.len(), 1, "{:?}", g.requests);
        assert_eq!(g.containers[SIA]["Id"], json!("old-1"));
        assert_eq!(g.containers[SIA]["Status"], json!(status));
        assert!(g.volumes_deleted.is_empty());
        let deletes = g.requests.iter().filter(|r| r.starts_with("DELETE"));
        assert!(deletes.clone().all(|r| !r.contains("old-1")), "{deletes:?}");
    }

    /// A deploy that may not start any more when the pull ends changes nothing.
    #[tokio::test]
    async fn a_deploy_refused_during_the_pull_changes_nothing() {
        for instance in [1, 2] {
            let (engine, state, direct, _dir) = direct_mock("running").await;
            state.lock().unwrap().refuse_from = Some(("/images/create".into(), direct.clone()));
            let err = deploy_gated(&engine, &direct_spec(instance), direct.gate())
                .await
                .unwrap_err();
            assert!(matches!(err, ContainerError::Refused(_)), "{err}");
            assert_only_the_old_one(&state, "running");
            for never in ["/stop", "/start", "/rename", "/containers/create"] {
                assert_eq!(requests_with(&state, never), 0, "copy {instance}: {never}");
            }
        }
    }

    /// The new container is asked for right before its start. Refused there, it goes, and the
    /// old one, asked for on its own, stays stopped under its name with its volumes.
    #[tokio::test]
    async fn a_deploy_refused_before_its_start_leaves_the_old_container_stopped() {
        let (engine, state, direct, _dir) = direct_mock("running").await;
        state.lock().unwrap().refuse_from = Some(("/containers/create".into(), direct.clone()));
        let err = deploy_gated(&engine, &direct_spec(1), direct.gate())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("kept stopped: not from this IP"), "{err}");
        assert_only_the_old_one(&state, "exited");
        assert_eq!(requests_with(&state, "/start"), 0);
        assert!(!engine.settling.pending(SIA));

        // A later copy, with nothing to put back.
        let (engine, state, direct, _dir) = direct_mock("running").await;
        state.lock().unwrap().refuse_from = Some(("/containers/create".into(), direct.clone()));
        let err = deploy_gated(&engine, &direct_spec(2), direct.gate())
            .await
            .unwrap_err();
        assert!(matches!(err, ContainerError::Refused(_)), "{err}");
        assert_only_the_old_one(&state, "running");
        assert_eq!(requests_with(&state, "/start"), 0);
    }

    /// Each way back to the old container asks before it starts it: a stop with no answer
    /// that can be used, a rename, a create, a start and a check that fail, and an answer
    /// about the new container over the 32 MiB limit.
    #[tokio::test]
    async fn every_rollback_asks_before_it_starts_the_old_container() {
        type Break = fn(&mut MockDaemonState);
        let ways: [(&str, &str, Break); 5] = [
            ("rename", "/rename", |g| g.rename_cut_once = true),
            ("create", "/containers/create", |g| {
                g.create_error = Some("no".into());
            }),
            ("start", "/cid-0001/start", |g| g.start_cut_once = true),
            ("check", "/cid-0001/start", |g| {
                g.exits_image = Some("sha256:new".into());
            }),
            ("answer over the limit", "/cid-0001/json", |g| {
                g.huge_once = Some("/cid-0001/json".into());
            }),
        ];
        for (way, during, break_it) in ways {
            for refused in [false, true] {
                let (engine, state, direct, _dir) = direct_mock("running").await;
                {
                    let mut g = state.lock().unwrap();
                    g.image_id = Some("sha256:new".into());
                    break_it(&mut g);
                    if refused {
                        g.refuse_from = Some((during.into(), direct.clone()));
                    }
                }
                let mut spec = update_spec();
                spec.expect_image = Some("sha256:new".into());
                let err = deploy_gated(&engine, &spec, direct.gate())
                    .await
                    .unwrap_err()
                    .to_string();
                let case = format!("{way}, refused {refused}: {err}");
                if way.contains("limit") {
                    assert!(err.contains("32 MiB"), "{case}");
                }
                assert_eq!(err.contains("is running again"), !refused, "{case}");
                assert_eq!(err.contains("kept stopped: not from"), refused, "{case}");
                assert_eq!(
                    requests_with(&state, "/old-1/start"),
                    usize::from(!refused),
                    "{case}"
                );
                assert_only_the_old_one(&state, if refused { "exited" } else { "running" });
                assert!(!engine.settling.pending(SIA), "{case}");
            }
        }
    }

    /// Leaving a route covers the new container. The old one is asked for without it.
    #[tokio::test]
    async fn a_rollback_does_not_use_the_consent_to_leave_a_route() {
        let (engine, state, direct, _dir) = direct_mock("running").await;
        state.lock().unwrap().start_cut_once = true;
        let gate = StartGate {
            leaving: Some(7),
            ..direct.gate()
        };
        deploy_gated(&engine, &direct_spec(1), gate)
            .await
            .unwrap_err();
        let asked: Vec<_> = direct.asked().into_iter().map(|(_, l)| l).collect();
        assert_eq!(asked, [Some(7), Some(7), None]);
    }

    /// A deploy that finds an update cut off in its check puts the old container back. Refused
    /// its start, the undo is complete all the same: the mark goes, so that the next deploy
    /// does not undo a container it did not make.
    #[tokio::test]
    async fn a_refused_recovery_keeps_the_old_container_stopped_and_ends_its_mark() {
        let (engine, state, direct, _dir) = direct_mock("running").await;
        {
            let mut g = state.lock().unwrap();
            g.refuse_from = Some(("/old-1/rename".into(), direct.clone()));
        }
        set_aside(&state, "running");
        engine.settling.write(SIA, &open_deploy(true)).unwrap();
        state.lock().unwrap().create_error = Some("no space".into());
        let said = Mutex::new(Vec::new());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let err = engine
            .deploy(
                &held,
                &direct_spec(1),
                direct.gate(),
                &|line| said.lock().unwrap().push(line.to_owned()),
                CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        let said = said.into_inner().unwrap().join("\n");
        assert!(said.contains("is kept stopped: not from this IP"), "{said}");
        // The deploy ends for a reason of its own. Why the service is down is said too.
        assert!(err.contains("no space"), "{err}");
        assert!(err.contains("is kept stopped: not from this IP"), "{err}");
        assert_only_the_old_one(&state, "exited");
        assert_eq!(requests_with(&state, "/start"), 0);
        assert!(!engine.settling.pending(SIA));
    }

    /// A start and a restart by hand ask right before they are sent, on the connection that
    /// takes them: one that the engine closed is not asked for.
    #[tokio::test]
    async fn a_start_by_hand_is_decided_on_the_connection_that_carries_it() {
        for restart in [false, true] {
            for reconnects in [false, true] {
                let (engine, state, direct, _dir) = direct_mock("exited").await;
                {
                    let mut g = state.lock().unwrap();
                    if reconnects {
                        g.close_once = Some(format!("/{SIA}/json"));
                        g.refuse_once_closed = Some(direct.clone());
                    } else {
                        g.refuse_from = Some((format!("/{SIA}/json"), direct.clone()));
                    }
                }
                let locker = SlugLocker::new();
                let (held, _g) = locker.try_lock("sia-hostd").unwrap();
                let (gate, cancel) = (direct.gate(), CancellationToken::new());
                let err = if restart {
                    engine
                        .restart(&held, "sia-hostd", 1, gate, 10, cancel)
                        .await
                } else {
                    engine.start(&held, "sia-hostd", 1, gate, cancel).await
                }
                .unwrap_err();
                assert!(matches!(err, ContainerError::Refused(_)), "{err}");
                assert_eq!(direct.asked().len(), 1);
                assert_eq!(
                    requests_with(&state, "start"),
                    0,
                    "neither start nor restart"
                );
            }
        }
    }

    const NET: &str = "net-now";

    /// The answer to a start: the filter is on [`NET`].
    fn now() -> &'static FilteredNetwork {
        static NOW: std::sync::LazyLock<FilteredNetwork> =
            std::sync::LazyLock::new(|| FilteredNetwork::applied(NET));
        &NOW
    }

    /// The filter holds the network `id`, or none.
    fn filter(id: Option<&str>) -> Arc<FakeLanFence> {
        Arc::new(FakeLanFence::new(FenceStatus {
            state: if id.is_some() { "applied" } else { "failed" }.to_owned(),
            network_id: id.unwrap_or_default().to_owned(),
            ..FenceStatus::default()
        }))
    }

    /// The gate of a gated service that starts on [`NET`], as `fence` knows it.
    fn on_filtered<'a>(direct: &'a FakeDirectStart, fence: &'a FakeLanFence) -> StartGate<'a> {
        StartGate {
            fence_network: Some(FenceNetwork { net: now(), fence }),
            ..direct.gate()
        }
    }

    /// Put the container `old-1` on the fence's network, as Docker shows it, or on more.
    fn attach_old(g: &mut MockDaemonState, networks: Value) {
        let c = g.containers.get_mut(SIA).unwrap();
        c["HostConfig"] = json!({"NetworkMode": FENCE_NETWORK});
        c["Networks"] = networks;
    }

    /// What the user does, step by step as the services crate does it.
    async fn by_hand(
        engine: &DockerEngine,
        what: &str,
        instance: u32,
        gate: StartGate<'_>,
    ) -> Result<(), ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        if what != "stop" {
            let settle = StartGate {
                fence_network: None,
                container: None,
                ..gate
            };
            let gated = gate.fence_network.is_some();
            let cancel = cancel.clone();
            let settled =
                engine.settle_before_start(&held, "sia-hostd", instance, settle, gated, cancel);
            if settled.await? == Some(Back::Started) {
                return Ok(());
            }
        }
        match what {
            "start" => {
                engine
                    .start(&held, "sia-hostd", instance, gate, cancel)
                    .await
            }
            "stop" => {
                engine
                    .stop(&held, "sia-hostd", instance, 1, QUIET, cancel)
                    .await
            }
            _ => {
                engine
                    .restart(&held, "sia-hostd", instance, gate, 1, cancel)
                    .await
            }
        }
    }

    /// A gated container is created for the filtered network by its ID, and the one look at it
    /// is enough for its first start. Without that ID nothing is touched.
    #[tokio::test]
    async fn a_gated_container_is_created_for_the_filtered_network() {
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        let mut spec = direct_spec(1);
        spec.network = Some(FENCE_NETWORK.to_owned());
        spec.labels
            .insert(LABEL_FENCE_GATED.to_owned(), "true".to_owned());
        for id in [None, Some("")] {
            let fence = filter(id);
            let net = id.map(FilteredNetwork::applied);
            let gate = StartGate {
                fence_network: net.as_ref().map(|net| FenceNetwork {
                    net,
                    fence: fence.as_ref(),
                }),
                ..direct.gate()
            };
            let err = deploy_gated(&engine, &spec, gate).await.unwrap_err();
            assert!(matches!(err, ContainerError::Refused(_)), "{err}");
            assert_only_the_old_one(&state, "exited");
            assert_eq!(requests_with(&state, "/images/create"), 0);
        }
        deploy_gated(&engine, &spec, on_filtered(&direct, &filter(Some(NET))))
            .await
            .unwrap();
        let g = state.lock().unwrap();
        assert_eq!(
            g.containers[SIA]["NetworkingConfig"]["EndpointsConfig"],
            json!({ FENCE_NETWORK: { "NetworkID": NET } })
        );
        let looks = g.requests.iter().filter(|r| r.contains("/cid-0001/json"));
        assert_eq!(looks.count(), 1);
    }

    /// Any other service sends no endpoint: Docker finds its network by the name.
    #[tokio::test]
    async fn a_fenced_container_that_is_not_gated_sends_no_endpoint() {
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        let mut spec = direct_spec(1);
        spec.network = Some(FENCE_NETWORK.to_owned());
        deploy_gated(&engine, &spec, direct.gate()).await.unwrap();
        let g = state.lock().unwrap();
        assert!(g.containers[SIA].get("NetworkingConfig").is_none());
    }

    /// A gated container that exists starts only while Docker shows it on the filtered
    /// network, by ID, and on no other: by hand and when a deploy puts it back.
    #[tokio::test]
    async fn a_gated_container_starts_only_on_the_filtered_network() {
        let alone = |id: &str| json!({ FENCE_NETWORK: { "NetworkID": id } });
        let mut two = alone(NET);
        two["home"] = json!({"NetworkID": "home-1"});
        let shown = [
            ("on it", alone(NET), Some(NET), true),
            ("on an old one", alone("net-old"), Some(NET), false),
            ("no ID", alone(""), Some(NET), false),
            (
                "no endpoint",
                json!({ FENCE_NETWORK: null }),
                Some(NET),
                false,
            ),
            ("on two", two, Some(NET), false),
            ("filter not known", alone(NET), None, false),
            ("no ID anywhere", alone(""), Some(""), false),
        ];
        for (case, networks, filtered, starts) in &shown {
            for what in ["start", "restart", "rollback"] {
                let (engine, state, direct, _dir) = direct_mock(if what == "rollback" {
                    "running"
                } else {
                    "exited"
                })
                .await;
                {
                    let mut g = state.lock().unwrap();
                    attach_old(&mut g, networks.clone());
                    // Known by its label alone when the gate names no network.
                    if filtered.is_none() {
                        g.containers.get_mut(SIA).unwrap()["Labels"][LABEL_FENCE_GATED] =
                            json!("true");
                    }
                    g.create_error = Some("no".into());
                }
                let fence = filter(*filtered);
                let net = filtered.map(FilteredNetwork::applied);
                let gate = StartGate {
                    fence_network: net.as_ref().map(|net| FenceNetwork {
                        net,
                        fence: fence.as_ref(),
                    }),
                    ..direct.gate()
                };
                if what == "rollback" {
                    let mut spec = direct_spec(1);
                    if filtered.is_some_and(|id| !id.is_empty()) {
                        spec.network = Some(FENCE_NETWORK.to_owned());
                    } else if filtered.is_some() {
                        continue; // Refused before anything is replaced.
                    }
                    let err = deploy_gated(&engine, &spec, gate).await.unwrap_err();
                    let left = "starts again behind the LAN fence";
                    assert!(err.to_string().contains(left), "{case}: {err}");
                } else {
                    let done = by_hand(&engine, what, 1, gate).await;
                    let refused = matches!(
                        &done,
                        Err(ContainerError::Refused(e)) if e.code == NOT_ON_NETWORK
                    );
                    assert_eq!(done.is_ok(), *starts, "{case}, {what}: {done:?}");
                    assert_eq!(refused, !starts, "{case}, {what}: {done:?}");
                }
                assert_eq!(
                    requests_with(&state, "/old-1/start") + requests_with(&state, "/old-1/restart"),
                    // The guard starts what an undo leaves.
                    usize::from(*starts && what != "rollback"),
                    "{case}, {what}"
                );
            }
        }
    }

    /// What Docker showed holds for the connection it came on: after a new one, the container
    /// is looked at again before the start.
    #[tokio::test]
    async fn a_gated_start_looks_again_on_a_new_connection() {
        let fence = filter(Some(NET));
        for moved in [false, true] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
                g.close_once = Some(format!("/{SIA}/json"));
                if moved {
                    g.once_closed = Some(|g| {
                        attach_old(g, json!({ FENCE_NETWORK: { "NetworkID": "other" } }));
                    });
                }
            }
            let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
            let (gate, cancel) = (on_filtered(&direct, &fence), CancellationToken::new());
            let done = engine.start(&held, "sia-hostd", 1, gate, cancel).await;
            assert_eq!(done.is_ok(), !moved, "{done:?}");
            assert_eq!(requests_with(&state, "/old-1/json"), 1);
            assert_eq!(requests_with(&state, "/old-1/start"), usize::from(!moved));
        }
    }

    /// The question comes once the connection can take the start, not while another request
    /// still has it.
    #[tokio::test]
    async fn a_start_that_waits_for_its_connection_is_decided_after_the_wait() {
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        let session = engine.open_engine_session().await.unwrap();
        state.lock().unwrap().refuse_from = Some(("/version".into(), direct.clone()));
        let gate = direct.gate();
        let limit = std::time::Duration::from_secs(10);
        let mut allowed = || gate.check("sia-hostd").is_ok();
        let (first, start) = tokio::join!(
            session.request(Method::GET, "/version", None, None, limit),
            session.request_here(Method::POST, "/containers/old-1/start", limit, &mut allowed),
        );
        first.unwrap();
        assert!(
            matches!(start, Err(crate::transport::TransportError::Withheld)),
            "{start:?}"
        );
        assert_eq!(requests_with(&state, "/start"), 0);
        // Nothing was sent, so the connection is as good as before.
        let after = session.request(Method::GET, "/version", None, None, limit);
        assert!(after.await.is_ok());
        session.close().await;
    }

    fn gated_spec() -> DeploySpec {
        let mut spec = direct_spec(1);
        spec.network = Some(FENCE_NETWORK.to_owned());
        spec
    }

    /// The network was filtered when the start or the deploy began, and is not any more when
    /// the start would go out: a start and a restart by hand, a new container, an old one.
    #[tokio::test]
    async fn a_gated_start_needs_the_filter_at_that_moment() {
        for (what, during) in [
            ("start", "/cashpilot-sia-hostd/json"),
            ("restart", "/cashpilot-sia-hostd/json"),
            ("deploy", "/containers/create"),
        ] {
            let (engine, state, direct, _dir) = direct_mock("running").await;
            let fence = filter(Some(NET));
            {
                let lost = Arc::clone(&fence);
                let mut g = state.lock().unwrap();
                attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
                g.once = Some((
                    during.into(),
                    Box::new(move |_| lost.set_status(FenceStatus::default())),
                ));
            }
            let gate = on_filtered(&direct, &fence);
            let done = match what {
                "deploy" => deploy_gated(&engine, &gated_spec(), gate).await.map(drop),
                _ => by_hand(&engine, what, 1, gate).await,
            };
            let err = done.unwrap_err().to_string();
            assert!(
                err.contains("the network that is filtered now is not known"),
                "{what}: {err}"
            );
            assert_eq!(requests_with(&state, "/start"), 0, "{what}");
            assert_eq!(requests_with(&state, "/restart"), 0, "{what}");
        }
    }

    /// A new gated container is looked at before its start, also on another connection than the
    /// one that made it.
    #[tokio::test]
    async fn a_new_gated_container_is_looked_at_on_a_new_connection() {
        // The connection goes after the create, or after the look.
        let cases = ["/containers/create", "/cid-0001/json"].map(|at| [(at, false), (at, true)]);
        for (closed_after, moved) in cases.into_iter().flatten() {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                g.close_once = Some(closed_after.into());
                if moved {
                    g.once_closed = Some(|g| {
                        g.containers.get_mut(SIA).unwrap()["Networks"] =
                            json!({ FENCE_NETWORK: { "NetworkID": "other" } });
                    });
                }
            }
            let fence = filter(Some(NET));
            let done = deploy_gated(&engine, &gated_spec(), on_filtered(&direct, &fence)).await;
            assert_eq!(done.is_ok(), !moved, "{done:?}");
            assert_eq!(
                requests_with(&state, "/cid-0001/start"),
                usize::from(!moved)
            );
        }
    }

    /// A start and a restart are for the container that the caller looked at.
    #[tokio::test]
    async fn an_action_by_hand_refuses_a_container_that_took_the_name() {
        for what in ["start", "restart"] {
            for (want, sent) in [("old-1", 1), ("older", 0)] {
                let (engine, state, direct, _dir) = direct_mock("exited").await;
                let gate = StartGate {
                    container: Some(want),
                    ..direct.gate()
                };
                let done = by_hand(&engine, what, 1, gate).await;
                assert_eq!(requests_with(&state, &format!("/{what}")), sent, "{done:?}");
                if sent == 0 {
                    let err = done.unwrap_err().to_string();
                    assert!(err.contains("was replaced meanwhile. Try again"), "{err}");
                }
            }
        }
    }

    /// The guard of the LAN fence knows of the user's stop before it, whatever the container is,
    /// and hears otherwise when the container still runs.
    #[tokio::test]
    async fn a_stop_by_hand_is_noted_before_it() {
        for (gated, refused, status) in [
            (false, false, "running"),
            (false, true, "running"),
            (true, false, "running"),
            (true, true, "running"),
            (true, true, "exited"),
        ] {
            let (engine, state, _, _dir) = direct_mock(status).await;
            {
                let mut g = state.lock().unwrap();
                if gated {
                    g.containers.get_mut(SIA).unwrap()["Labels"][LABEL_FENCE_GATED] = json!("true");
                }
                if refused {
                    g.refuse_once = Some("/stop".into());
                }
            }
            let mark_stopped = |name: &str, stopped: bool| {
                let line = format!("NOTE {name} {stopped}");
                state.lock().unwrap().requests.push(line);
                Ok(true)
            };
            let note = StopNote {
                mark_stopped: &mark_stopped,
                ..QUIET
            };
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
            assert_eq!(done.is_err(), refused && status == "running", "{done:?}");
            let lines = state.lock().unwrap().requests.clone();
            let on = format!("NOTE {SIA} true");
            let noted = lines.iter().position(|l| *l == on).unwrap();
            let mut want = vec![
                format!("GET /v1.45/containers/{SIA}/json"),
                "POST /v1.45/containers/old-1/stop".to_owned(),
            ];
            if refused {
                want.push("GET /v1.45/containers/old-1/json".to_owned());
                if status == "running" {
                    want.push(format!("NOTE {SIA} false"));
                }
            }
            assert_eq!(lines[noted + 1..], want);
        }
    }

    /// A stop that cannot be noted is carried out all the same. The user is told: with an error
    /// where the guard of the LAN fence could start the container again, or where that cannot be
    /// told, and otherwise with a warning. The same for what a removal does first.
    #[tokio::test]
    async fn a_stop_that_cannot_be_noted_is_carried_out_and_told() {
        for (case, error) in [
            ("nothing", false),
            ("by service", true),
            ("by label", true),
            ("not listed", true),
            ("list refused", true),
            ("old one by label", true),
            ("only a proxied one", true),
        ] {
            for remove in [false, true] {
                let (engine, state, _, _dir) = direct_mock("running").await;
                {
                    let mut g = state.lock().unwrap();
                    let c = g.containers.get_mut(SIA).unwrap();
                    match case {
                        "by label" => c["Labels"][LABEL_FENCE_GATED] = json!("true"),
                        "not listed" => c["Unlisted"] = json!(true),
                        "list refused" => g.refuse_once = Some("/containers/json".into()),
                        "old one by label" => {
                            let aside = format!("{SIA}-replaced");
                            let mut old =
                                desktop_container("older-1", &aside, "sha256:x", "exited");
                            old["Labels"][LABEL_FENCE_GATED] = json!("true");
                            g.containers.insert(aside, old);
                        }
                        // It says nothing about a direct one that a deploy can still leave.
                        "only a proxied one" => {
                            c["Labels"]["cashpilot.proxy"] = json!("7");
                            give_name(&mut g, SIA, &format!("{SIA}-p7"));
                        }
                        _ => {}
                    }
                }
                let note = StopNote {
                    gated: case == "by service",
                    mark_stopped: &|_, _| Err("disk full".to_owned()),
                    container: None,
                };
                let locker = SlugLocker::new();
                let (held, _g) = locker.try_lock("sia-hostd").unwrap();
                let cancel = CancellationToken::new();
                let told = if remove {
                    let session = engine.open_session(cancel.clone()).await.unwrap();
                    let wish = session.not_wanted(&held, "sia-hostd", 1, note, cancel);
                    wish.await.unwrap()
                } else {
                    let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
                    if let Some(c) = state.lock().unwrap().containers.get(SIA) {
                        assert_eq!(c["Status"], "exited");
                    }
                    done.err().map(|e| e.to_string())
                };
                let said = engine.take_warnings();
                assert_eq!(told.is_some(), error, "{case}: {told:?}");
                assert_eq!(said.len(), usize::from(!error), "{case}: {said:?}");
                let what = told.unwrap_or_else(|| said.concat());
                assert!(what.contains("disk full"), "{case}: {what}");
                let again = what.contains("may start again by itself");
                assert_eq!(again, error, "{case}: {what}");
            }
        }
    }

    /// An interrupted update of a gated service is put back and left to the fence, also when
    /// the old container has no label that says so.
    #[tokio::test]
    async fn a_recovered_gated_container_is_left_to_the_fence() {
        for gated in [false, true] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                let mut old = g.containers.remove(SIA).unwrap();
                old["Name"] = json!(format!("/{SIA}-replaced"));
                g.containers.insert(format!("{SIA}-replaced"), old);
            }
            engine.settling.write(SIA, &open_deploy(true)).unwrap();
            let fence = filter(Some(NET));
            let gate = if gated {
                on_filtered(&direct, &fence)
            } else {
                direct.gate()
            };
            recover(&engine, gate).await.unwrap();
            assert_only_the_old_one(&state, if gated { "exited" } else { "running" });
        }
    }

    /// A start, stop and restart by hand look a name up once, and act on the container they
    /// found: only this copy of this service, and never a proxied one.
    #[tokio::test]
    async fn an_action_by_hand_is_for_the_container_that_was_checked() {
        for what in ["start", "stop", "restart"] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            by_hand(&engine, what, 1, direct.gate()).await.unwrap();
            let sent = |by: &str| requests_with(&state, &format!("/{by}/{what}"));
            assert_eq!((sent("old-1"), sent(SIA)), (1, 0), "{what}");

            for (key, value) in [
                (LABEL_SERVICE, "other"),
                (LABEL_INSTANCE, "2"),
                (LABEL_PROXY, "7"),
                (LABEL_ROLE, "tunnel"),
            ] {
                let (engine, state, direct, _dir) = direct_mock("exited").await;
                state.lock().unwrap().containers.get_mut(SIA).unwrap()["Labels"][key] =
                    json!(value);
                let err = by_hand(&engine, what, 1, direct.gate()).await.unwrap_err();
                assert!(matches!(err, ContainerError::Conflict(_)), "{err}");
                assert_eq!(requests_with(&state, &format!("/{what}")), 0, "{key}");
            }
        }
    }

    /// Docker answers 404 for a container that is gone and for a network that is gone. For one
    /// that runs only behind the fence, the answer says what helps, at a create too.
    #[tokio::test]
    async fn a_missing_container_and_a_missing_network_are_told_apart() {
        let fence = filter(Some(NET));
        for what in ["start", "restart"] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
                g.start_missing = Some("No such container: old-1".into());
            }
            let gate = || on_filtered(&direct, &fence);
            let err = by_hand(&engine, what, 1, gate()).await.unwrap_err();
            assert!(matches!(err, ContainerError::NotFound(_)), "{err}");
            let text = err.to_string();
            assert!(text.contains("was replaced meanwhile. Try again"), "{text}");
            let sent = requests_with(&state, &format!("/{what}"));
            assert_eq!(sent, 1, "no second try");

            state.lock().unwrap().start_missing = Some("network net-old not found".into());
            let err = by_hand(&engine, what, 1, gate()).await.unwrap_err();
            assert!(
                matches!(&err, ContainerError::Refused(e) if e.code == NOT_ON_NETWORK),
                "{err}"
            );
            let text = err.to_string();
            assert!(
                text.contains("network net-old not found. Deploy cashpilot-sia-hostd again"),
                "{text}"
            );
        }
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        state.lock().unwrap().create_error = Some("network net-1 not found".into());
        let err = deploy_gated(&engine, &gated_spec(), on_filtered(&direct, &fence))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("network net-1 not found. Deploy cashpilot-sia-hostd again"),
            "{err}"
        );
    }

    /// For any other service the answer is Docker's own, with the name that the user knows and
    /// never an ID.
    #[tokio::test]
    async fn an_ordinary_action_fails_with_what_docker_said() {
        for (says, missing, kind) in [
            ("No such container: ID", true, "NotFound"),
            ("network net-old not found", true, "NotFound"),
            ("the disk of ID is full", false, "Failed"),
        ] {
            for what in ["start", "stop", "restart", "deploy"] {
                // A stop that fails for one that is down is no failure.
                let status = if what == "stop" { "running" } else { "exited" };
                let (engine, state, direct, _dir) = direct_mock(status).await;
                let id = if what == "deploy" {
                    "cid-0001"
                } else {
                    "old-1"
                };
                {
                    let message = Some(says.replace("ID", id));
                    let mut g = state.lock().unwrap();
                    match (what, missing) {
                        ("stop", _) => {
                            g.stop_fails = message.map(|m| (if missing { 404 } else { 500 }, m));
                        }
                        (_, true) => g.start_missing = message,
                        (_, false) => g.start_error = message,
                    }
                }
                let done = if what == "deploy" {
                    deploy_gated(&engine, &direct_spec(1), direct.gate())
                        .await
                        .map(drop)
                } else {
                    by_hand(&engine, what, 1, direct.gate()).await
                };
                if what == "stop" && missing {
                    done.expect("one that is gone does not run");
                    continue;
                }
                let err = done.unwrap_err();
                let case = format!("{what}, {says}: {err:?}");
                assert!(format!("{err:?}").starts_with(kind), "{case}");
                let verb = if what == "deploy" { "start" } else { what };
                let said = says.replace("ID", SIA);
                let want = if missing {
                    format!("{verb} {SIA}: {said}")
                } else {
                    format!("{verb} {SIA} failed (500 Internal Server Error): {said}")
                };
                let text = err.to_string();
                assert!(text.contains(&want), "{case}");
                assert!(!text.contains(id), "{case}");
                assert!(!text.contains("Deploy it again"), "{case}");
            }
        }
    }

    /// A create that finds no network is Docker's own answer for such a service too, and a stop
    /// that fails names the container for one behind the fence too.
    #[tokio::test]
    async fn a_failed_create_or_gated_stop_says_what_docker_said() {
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        state.lock().unwrap().create_error = Some("network net-old not found".into());
        let done = deploy_gated(&engine, &direct_spec(1), direct.gate()).await;
        let err = done.unwrap_err().to_string();
        assert!(err.contains("network net-old not found"), "{err}");
        assert!(!err.contains("Deploy cashpilot-sia-hostd again"), "{err}");

        let (engine, state, _direct, _dir) = direct_mock("running").await;
        state.lock().unwrap().stop_fails = Some((500, "the disk of old-1 is full".into()));
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let note = StopNote {
            gated: true,
            mark_stopped: &|_, _| Ok(true),
            container: None,
        };
        let cancel = CancellationToken::new();
        let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
        let err = done.unwrap_err().to_string();
        assert!(err.contains(&format!("the disk of {SIA} is full")), "{err}");
        assert!(!err.contains("old-1"), "{err}");
    }

    /// The route and the setting can wait for the store. A filter that goes during that wait
    /// stops the start all the same.
    #[tokio::test]
    async fn the_filter_is_asked_last() {
        struct Slow(Arc<FakeLanFence>);
        impl cashpilot_desktop_app::DirectStart for Slow {
            fn direct_start_allowed(
                &self,
                _: &str,
                _: Option<i64>,
            ) -> Result<(), cashpilot_desktop_app::RouteError> {
                self.0.set_status(FenceStatus::default());
                Ok(())
            }
        }
        for what in ["start", "restart"] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            attach_old(
                &mut state.lock().unwrap(),
                json!({ FENCE_NETWORK: { "NetworkID": NET } }),
            );
            let fence = filter(Some(NET));
            let slow = Slow(Arc::clone(&fence));
            let gate = StartGate {
                direct: &slow,
                ..on_filtered(&direct, &fence)
            };
            let err = by_hand(&engine, what, 1, gate).await.unwrap_err();
            assert!(
                err.to_string()
                    .contains("the network that is filtered now is not known"),
                "{err}"
            );
            assert_eq!(requests_with(&state, &format!("/{what}")), 0);
        }
    }

    /// The look at a checked build shows the network too. A new container that is on another
    /// one never starts, and the old one is back.
    #[tokio::test]
    async fn a_checked_build_on_another_network_never_starts() {
        for moved in [false, true] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                g.image_id = Some("sha256:new".to_owned());
                g.once = Some((
                    "/cid-0001/json".into(),
                    Box::new(move |g| {
                        if moved {
                            let new = g.containers.get_mut(SIA).unwrap();
                            new["Networks"] = json!({ FENCE_NETWORK: { "NetworkID": "net-old" } });
                        }
                    }),
                ));
            }
            let mut spec = gated_spec();
            spec.expect_image = Some("sha256:new".to_owned());
            let fence = filter(Some(NET));
            let done = deploy_gated(&engine, &spec, on_filtered(&direct, &fence)).await;
            assert_eq!(done.is_err(), moved, "{done:?}");
            let starts = requests_with(&state, "/cid-0001/start");
            assert_eq!(starts, usize::from(!moved));
            if moved {
                assert_only_the_old_one(&state, "exited");
            }
        }
    }

    /// A stop for one container does not stop another one that has its name by now.
    #[tokio::test]
    async fn a_stop_by_id_leaves_a_newer_container_alone() {
        for (id, stops) in [("old-1", 1), ("gone-1", 0)] {
            let (engine, state, _direct, _dir) = direct_mock("running").await;
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let note = StopNote {
                container: Some(id),
                ..QUIET
            };
            let cancel = CancellationToken::new();
            let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
            assert_eq!(done.is_ok(), stops == 1, "{id}: {done:?}");
            assert_eq!(requests_with(&state, "/stop"), stops, "{id}");
        }
    }

    /// The endpoint carries the network's ID, so that Docker keeps it for a stopped container.
    #[tokio::test]
    async fn a_connect_sends_the_network_id_in_the_endpoint() {
        let (engine, state, _, _dir) = direct_mock("exited").await;
        engine
            .connect_network(NET, "old-1", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            state.lock().unwrap().connects,
            [(
                NET.to_owned(),
                json!({"Container": "old-1", "EndpointConfig": {"NetworkID": NET}})
            )]
        );
    }

    /// The direct containers of `sia-hostd` as Docker keeps them after a first start: each
    /// name with its status and restart policy.
    async fn hold_mock(
        have: &[(&str, &str, &str)],
    ) -> (
        DockerEngine,
        Arc<Mutex<MockDaemonState>>,
        FakeDirectStart,
        tempfile::TempDir,
    ) {
        let (engine, state, _) = start_mock_daemon().await;
        let dir = tempfile::tempdir().unwrap();
        engine.set_holds_dir(dir.path());
        for (n, (name, status, policy)) in have.iter().enumerate() {
            let mut c = desktop_container(&format!("id-{n}"), name, "sha256:old", status);
            c["HostConfig"]["RestartPolicy"] = json!({ "Name": policy });
            c["HasBeenStarted"] = json!(true);
            state
                .lock()
                .unwrap()
                .containers
                .insert((*name).to_owned(), c);
        }
        let direct = FakeDirectStart::default();
        direct.refuse("proxied_only");
        (engine, state, direct, dir)
    }

    /// One pass over `sia-hostd`, its second step only when the first one asks for it. What the fence's guard is told goes into the list of
    /// requests, so that its place among them shows; with `untold` it cannot be told.
    async fn settle(
        engine: &DockerEngine,
        state: &Arc<Mutex<MockDaemonState>>,
        direct: &FakeDirectStart,
        gated: bool,
        untold: bool,
    ) -> Result<DirectSettled, ContainerError> {
        let cancel = CancellationToken::new();
        let found = engine.direct_slugs(true, cancel.clone()).await?;
        assert_eq!(found.slugs.keys().collect::<Vec<_>>(), ["sia-hostd"]);
        let mark_stopped = |name: &str, stopped: bool| {
            if untold {
                return Err("disk full".to_owned());
            }
            let line = format!("NOTE {name} {stopped}");
            state.lock().unwrap().requests.push(line);
            Ok(true)
        };
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let hold = DirectHold {
            direct,
            gated,
            stop_timeout_secs: 1,
            mark_stopped: &mark_stopped,
            step: HoldStep::Policy,
        };
        let mut done = engine
            .settle_direct(&held, "sia-hostd", hold, cancel.clone())
            .await?;
        assert!(done.stopped.is_empty(), "{done:?}");
        if std::mem::take(&mut done.up) {
            let hold = DirectHold {
                step: HoldStep::Stop,
                ..hold
            };
            let then = engine.settle_direct(&held, "sia-hostd", hold, cancel);
            let then = then.await?;
            done.stopped = then.stopped;
            for one in then.left {
                if !done.left.contains(&one) {
                    done.left.push(one);
                }
            }
        }
        Ok(done)
    }

    /// What the loops of the app ask ends with the app, also on a Docker that takes the connection
    /// and never answers.
    #[tokio::test]
    async fn a_docker_that_hangs_does_not_hold_up_what_the_loops_ask() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = ResolvedEndpoint {
            given: String::new(),
            target: EndpointTarget::Tcp {
                host: "127.0.0.1".to_owned(),
                port: silent.local_addr().unwrap().port(),
                base_path: String::new(),
                tls: None,
            },
            context: String::new(),
            api_version: String::new(),
            named: true,
        };
        let engine = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        let direct = FakeDirectStart::default();
        let mark_stopped = |_: &str, _: bool| Ok(true);
        let hold = DirectHold {
            direct: &direct,
            gated: false,
            stop_timeout_secs: 1,
            mark_stopped: &mark_stopped,
            step: HoldStep::Policy,
        };
        let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
        for what in ["the engine", "the services", "one service", "the secrets"] {
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            let ask = async {
                match what {
                    "the engine" => engine.engine_now(&stop).await.is_err(),
                    "the services" => engine.direct_slugs(true, stop).await.is_err(),
                    "one service" => {
                        let done = engine.settle_direct(&held, "sia-hostd", hold, stop);
                        done.await.is_err()
                    }
                    _ => engine.environments_of_unfinished(&stop).await.is_err(),
                }
            };
            let end = async {
                let open = silent.accept().await.unwrap();
                cancel.cancel();
                open
            };
            let both = async { tokio::join!(ask, end) };
            let ended = tokio::time::timeout(Duration::from_secs(2), both).await;
            assert!(ended.expect(what).0, "{what}");
        }
    }

    /// The engine of the next start of the app, on the same data.
    fn later_start(engine: &DockerEngine, dir: &tempfile::TempDir) -> DockerEngine {
        let later = DockerEngine::with_endpoint(engine.endpoint().unwrap(), engine.env.clone());
        later.set_holds_dir(dir.path());
        later
    }

    /// Name, status and restart policy of every container.
    fn held_state(state: &Arc<Mutex<MockDaemonState>>) -> Vec<(String, String, String)> {
        let g = state.lock().unwrap();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        g.containers
            .iter()
            .map(|(name, c)| {
                let policy = &c["HostConfig"]["RestartPolicy"]["Name"];
                (name.clone(), text(&c["Status"]), text(policy))
            })
            .collect()
    }

    /// What Docker does with its containers when it starts again.
    fn reboot(state: &Arc<Mutex<MockDaemonState>>) {
        for c in state.lock().unwrap().containers.values_mut() {
            let policy = &c["HostConfig"]["RestartPolicy"]["Name"];
            let again = c["HasBeenStarted"] == true
                && (policy == "always" || policy == "unless-stopped" && c["StoppedByHand"] != true);
            if again {
                c["Status"] = json!("running");
            } else if c["Status"] != "created" {
                c["Status"] = json!("exited");
            }
        }
    }

    fn row(name: &str, status: &str, policy: &str) -> (String, String, String) {
        (name.to_owned(), status.to_owned(), policy.to_owned())
    }

    /// A container that is down has nothing to stop, but Docker would start it again at its
    /// own next start. The restart policy alone keeps it down, a set-aside one's too.
    #[tokio::test]
    async fn a_hold_keeps_docker_from_starting_what_is_down() {
        let aside = format!("{SIA}-replaced");
        let have = [
            (SIA, "exited", "unless-stopped"),
            (aside.as_str(), "exited", "unless-stopped"),
        ];
        let (_, control, _, _dir) = hold_mock(&have).await;
        reboot(&control);
        assert_eq!(held_state(&control)[0].1, "running", "without a hold");

        let (engine, state, direct, _dir) = hold_mock(&have).await;
        let done = settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert_eq!(done, DirectSettled::default());
        assert_eq!(requests_with(&state, "/stop"), 0);
        reboot(&state);
        assert_eq!(
            held_state(&state),
            [row(SIA, "exited", "no"), row(&aside, "exited", "no")]
        );
    }

    /// What is up is stopped by its ID, a paused one too, also when Docker does not change
    /// the restart policy. That one is named, and a later start of the app finishes it.
    #[tokio::test]
    async fn a_hold_stops_what_is_up() {
        for (status, by_status) in [
            ("running", false),
            ("restarting", false),
            ("paused", false),
            ("paused", true),
        ] {
            for refused in [false, true] {
                let have = [(SIA, status, "unless-stopped")];
                let (engine, state, direct, dir) = hold_mock(&have).await;
                // An engine that says only by the status that a paused one is up.
                state.lock().unwrap().containers.get_mut(SIA).unwrap()["StatusOnly"] =
                    json!(by_status);
                if refused {
                    state.lock().unwrap().refuse_once = Some("/update".into());
                }
                let done = settle(&engine, &state, &direct, false, false)
                    .await
                    .unwrap();
                let why = "not from this IP: proxied_only".to_owned();
                assert_eq!(done.stopped, [(1, why)], "{status}");
                assert_eq!(requests_with(&state, "/id-0/stop"), 1, "{status}");
                assert_eq!(done.left.len(), usize::from(refused), "{:?}", done.left);
                assert!(done.left.iter().all(|l| l.starts_with(SIA)), "{done:?}");
                assert_eq!(held_state(&state)[0].1, "exited", "{status}");

                let later = later_start(&engine, &dir);
                let again = settle(&later, &state, &direct, false, false).await.unwrap();
                assert_eq!(again, DirectSettled::default(), "{status}");
                assert_eq!(held_state(&state), [row(SIA, "exited", "no")], "{status}");
            }
        }
    }

    /// Allowed again, after the app itself started anew: Docker may start the container by
    /// itself as before, and nothing is started. One that the pass stopped stays down until
    /// the user starts it. A policy that the user set and a gated container stay at `no`.
    #[tokio::test]
    async fn a_hold_that_ends_gives_back_only_what_it_took() {
        for (gated, before, after) in [
            (false, "unless-stopped", "unless-stopped"),
            (false, "no", "no"),
            (true, "unless-stopped", "no"),
        ] {
            let (engine, state, direct, dir) = hold_mock(&[(SIA, "running", before)]).await;
            settle(&engine, &state, &direct, gated, false)
                .await
                .unwrap();
            assert_eq!(held_state(&state), [row(SIA, "exited", "no")]);

            let later = later_start(&engine, &dir);
            let cancel = CancellationToken::new();
            let marked = later.direct_slugs(false, cancel.clone()).await.unwrap();
            assert_eq!(marked.slugs.contains_key("sia-hostd"), before != "no");
            direct.allow();
            let done = settle(&later, &state, &direct, gated, false).await.unwrap();
            assert_eq!(done, DirectSettled::default());
            assert_eq!(held_state(&state), [row(SIA, "exited", after)]);
            assert_eq!(requests_with(&state, "/start"), 0);
            let none = later.direct_slugs(false, cancel).await.unwrap();
            assert_eq!(none, DirectServices::default());
            reboot(&state);
            assert_eq!(held_state(&state)[0].1, "exited", "it was stopped by hand");
        }
    }

    /// The fence's guard starts a gated container that nobody stopped. So it is told before
    /// the stop, told otherwise when the stop failed, and told later when it could not be.
    #[tokio::test]
    async fn a_hold_tells_the_guard_before_it_stops_a_gated_container() {
        let have = [(SIA, "running", "no")];
        let (engine, state, direct, _dir) = hold_mock(&have).await;
        let done = settle(&engine, &state, &direct, true, false).await.unwrap();
        assert!(done.left.is_empty(), "{done:?}");
        let lines = state.lock().unwrap().requests.clone();
        let at = |pat: &str| lines.iter().position(|l| l.contains(pat)).unwrap();
        assert!(at(&format!("NOTE {SIA} true")) < at("/stop"), "{lines:?}");

        // By its label alone, and the stop fails.
        let (engine, state, direct, _dir) = hold_mock(&have).await;
        {
            let mut g = state.lock().unwrap();
            g.containers.get_mut(SIA).unwrap()["Labels"][LABEL_FENCE_GATED] = json!("true");
            g.refuse_once = Some("/stop".into());
        }
        let done = settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert!(done.stopped.is_empty() && done.left.len() == 1, "{done:?}");
        let last = state.lock().unwrap().requests.last().cloned();
        assert_eq!(last, Some(format!("NOTE {SIA} false")));

        // The guard cannot be told: stopped all the same, named, and told by a later pass.
        let (engine, state, direct, _dir) = hold_mock(&have).await;
        let done = settle(&engine, &state, &direct, true, true).await.unwrap();
        assert_eq!((done.stopped.len(), done.left.len()), (1, 1), "{done:?}");
        assert!(done.left[0].contains("disk full"), "{done:?}");
        let done = settle(&engine, &state, &direct, true, false).await.unwrap();
        assert_eq!(done, DirectSettled::default());
        assert_eq!(requests_with(&state, &format!("NOTE {SIA} true")), 1);
        settle(&engine, &state, &direct, true, false).await.unwrap();
        assert_eq!(requests_with(&state, "NOTE"), 1, "told once");
    }

    /// The guard could not be told of a stop, and the app starts anew. The next pass tells it,
    /// also when the hold is over by then, and also when the note cannot be read.
    #[tokio::test]
    async fn a_stop_that_the_guard_does_not_know_outlives_the_app() {
        for (lifted, readable) in [(false, true), (true, true), (true, false)] {
            let (engine, state, direct, dir) = hold_mock(&[(SIA, "running", "no")]).await;
            settle(&engine, &state, &direct, true, true).await.unwrap();
            assert_eq!(held_state(&state)[0].1, "exited");
            if !readable {
                let folder = std::fs::read_dir(dir.path().join("stops"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap();
                let note = folder.path().join("id-0");
                std::fs::remove_file(&note).unwrap();
                std::fs::create_dir(&note).unwrap();
            }
            if lifted {
                direct.allow();
            }
            let later = later_start(&engine, &dir);
            let cancel = CancellationToken::new();
            let slugs = later.direct_slugs(false, cancel).await.unwrap();
            assert_eq!(slugs.slugs.get("sia-hostd"), Some(&true), "it needs a pass");
            // Not told, and not forgotten, as long as Docker does not say whether it runs.
            let status = |now: &str| {
                state.lock().unwrap().containers.get_mut(SIA).unwrap()["Status"] = json!(now);
            };
            status("a new word");
            let done = settle(&later, &state, &direct, true, false).await.unwrap();
            assert_eq!(done.left.len(), 1, "{done:?}");
            assert_eq!(requests_with(&state, &format!("NOTE {SIA} true")), 0);
            assert_eq!(later.holds.is_untold("id-0"), Some(true));
            status("exited");
            let done = settle(&later, &state, &direct, true, false).await.unwrap();
            // A note that cannot be removed is still open.
            assert_eq!(done.left.len(), usize::from(!readable), "{done:?}");
            assert!(done.left.iter().all(|l| l.contains("remove")), "{done:?}");
            assert_eq!(
                requests_with(&state, &format!("NOTE {SIA} true")),
                1,
                "lifted {lifted}, readable {readable}"
            );
            assert_eq!(requests_with(&state, "/start"), 0);
            if readable {
                assert!(later.holds.is_empty());
            }
        }
    }

    /// A note that could not be written either is kept while the app runs, and told by the
    /// next pass.
    #[tokio::test]
    async fn a_stop_that_could_not_be_noted_is_kept_in_memory() {
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "running", "no")]).await;
        std::fs::write(dir.path().join("stops"), b"").unwrap();
        for _ in 0..2 {
            let done = settle(&engine, &state, &direct, true, true).await.unwrap();
            assert_eq!(done.left, [format!("{SIA} (disk full)")], "still open");
        }
        assert!(!engine.holds.is_empty());
        assert_eq!(engine.holds.is_untold("id-0"), Some(true));
        settle(&engine, &state, &direct, true, false).await.unwrap();
        assert_eq!(requests_with(&state, &format!("NOTE {SIA} true")), 1);

        // The folder can be read, and says nothing of the note that it did not take.
        let (engine, _state, _, _dir) = hold_mock(&[]).await;
        let id = "no such folder/id-0";
        engine.holds.note_untold(id);
        assert!(!engine.holds.untold.all().0.contains(id));
        assert_eq!(engine.holds.is_untold(id), Some(true));
        assert!(!engine.holds.is_empty());
        engine.holds.told(id).unwrap();
        assert!(engine.holds.is_empty());
    }

    /// Who asks which stops are open gets the notes of an earlier run of the app too, before
    /// any pass. A folder that is not there has none, and one that cannot be read is an error.
    #[tokio::test]
    async fn open_stops_are_known_without_a_pass() {
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "running", "no")]).await;
        assert_eq!(engine.open_stops(), Ok(BTreeSet::new()), "no folder yet");
        settle(&engine, &state, &direct, true, true).await.unwrap();
        let open = Ok(BTreeSet::from(["id-0".to_owned()]));
        assert_eq!(engine.open_stops(), open);
        let later = later_start(&engine, &dir);
        assert_eq!(later.open_stops(), open, "after a start of the app");
        settle(&later, &state, &direct, true, false).await.unwrap();
        assert_eq!(later.open_stops(), Ok(BTreeSet::new()), "the guard knows");

        // One that is in memory only.
        let id = "no such folder/id-0";
        later.holds.note_untold(id);
        assert_eq!(later.open_stops(), Ok(BTreeSet::from([id.to_owned()])));

        let endpoint = endpoint_key(&engine);
        let folder = dir.path().join("stops").join(endpoint);
        std::fs::remove_dir(&folder).unwrap();
        std::fs::write(&folder, b"").unwrap();
        assert!(later.open_stops().is_err(), "it cannot be read");

        let unset = DockerEngine::with_endpoint(engine.endpoint().unwrap(), engine.env.clone());
        assert_eq!(unset.open_stops(), Ok(BTreeSet::new()), "no folder set");
    }

    /// The hold stopped it and could tell nobody. The user then stops it again, which cannot be
    /// noted either. The user is told, and the note of the hold stays.
    #[tokio::test]
    async fn a_failed_stop_by_hand_keeps_the_note_of_the_hold() {
        let (engine, state, direct, _dir) = hold_mock(&[(SIA, "running", "no")]).await;
        settle(&engine, &state, &direct, true, true).await.unwrap();
        let told = Mutex::new(Vec::new());
        let mark_stopped = |_: &str, stopped: bool| {
            told.lock().unwrap().push(stopped);
            Err("disk full".to_owned())
        };
        let note = StopNote {
            gated: true,
            mark_stopped: &mark_stopped,
            container: None,
        };
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
        assert!(done.is_err(), "{done:?}");
        assert_eq!(*told.lock().unwrap(), [true], "it is down");
        let open = BTreeSet::from(["id-0".to_owned()]);
        assert_eq!(engine.open_stops(), Ok(open));
    }

    /// The user starts it by hand: that stop is over, and nobody is told of it any more.
    #[tokio::test]
    async fn a_start_by_hand_ends_the_note_of_a_stop() {
        for what in ["start", "restart"] {
            let (engine, state, direct, _dir) = hold_mock(&[(SIA, "running", "no")]).await;
            settle(&engine, &state, &direct, true, true).await.unwrap();
            assert_eq!(engine.holds.is_untold("id-0"), Some(true));
            direct.allow();
            by_hand(&engine, what, 1, direct.gate()).await.unwrap();
            assert_eq!(engine.holds.is_untold("id-0"), Some(false), "{what}");
        }
    }

    /// What Docker leaves out is not taken for "down" or for "no": the container is named, and
    /// what can be done is done. A listing that still says that it runs is enough to stop it.
    #[tokio::test]
    async fn a_hold_names_what_docker_does_not_say() {
        let have = [(SIA, "running", "unless-stopped")];
        type Break = fn(&mut Value);
        let cases: [(&str, Break, &str, usize, &str); 6] = [
            (
                "a new word",
                |c| c["Status"] = json!("a new word"),
                "whether it runs",
                0,
                "no",
            ),
            (
                "no state, and the list says that it is down",
                |c| {
                    c["NoState"] = json!(true);
                    c["Status"] = json!("exited");
                },
                "whether it runs",
                0,
                "no",
            ),
            ("no state", |c| c["NoState"] = json!(true), "", 1, "no"),
            (
                "no status",
                |c| c["Status"] = json!(""),
                "whether it runs",
                0,
                "no",
            ),
            (
                "no policy",
                |c| c["HostConfig"] = json!({}),
                "its restart policy",
                1,
                "",
            ),
            (
                "no policy name",
                |c| c["HostConfig"]["RestartPolicy"] = json!({}),
                "its restart policy",
                1,
                "",
            ),
        ];
        for (case, break_it, named, stops, policy) in cases {
            let (engine, state, direct, _dir) = hold_mock(&have).await;
            break_it(state.lock().unwrap().containers.get_mut(SIA).unwrap());
            let done = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(done.left.len(), usize::from(!named.is_empty()), "{case}");
            assert!(done.left.iter().all(|l| l.contains(named)), "{done:?}");
            assert_eq!(requests_with(&state, "/stop"), stops, "{case}");
            assert_eq!(held_state(&state)[0].2, policy, "{case}");
        }
    }

    /// A container that Docker lists without its ID, name or service is named. What can be done
    /// for it is done by its ID, and nothing is ever asked with an empty one.
    #[tokio::test]
    async fn a_hold_names_what_docker_does_not_describe() {
        for (blank, stops) in [("ID", 0), ("name", 1), ("service", 0)] {
            let have = [
                (SIA, "running", "unless-stopped"),
                ("whole", "exited", "no"),
            ];
            let (engine, state, direct, _dir) = hold_mock(&have).await;
            {
                let mut g = state.lock().unwrap();
                let c = g.containers.get_mut(SIA).unwrap();
                c["Blank"] = json!(blank);
                if blank == "service" {
                    c["Labels"]["cashpilot.service"] = json!("");
                }
            }
            let cancel = CancellationToken::new();
            let found = engine.direct_slugs(true, cancel).await.unwrap();
            assert_eq!(found.left.len(), 1, "{found:?}");
            let text = format!("did not say its {blank}");
            assert!(found.left[0].contains(&text), "{found:?}");
            let done = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(done.left, found.left, "{blank}");
            assert_eq!(done.stopped.len(), stops, "{blank}");
            assert_eq!(requests_with(&state, "/id-0/stop"), stops, "{blank}");
            assert_eq!(requests_with(&state, "/containers//"), 0, "{blank}");
        }
    }

    /// It was down at the first look and started before the policy changed: it is stopped.
    #[tokio::test]
    async fn a_hold_stops_what_started_after_its_first_look() {
        let (engine, state, direct, _dir) = hold_mock(&[(SIA, "exited", "unless-stopped")]).await;
        state.lock().unwrap().once = Some((
            "/update".into(),
            Box::new(|g| g.containers.get_mut(SIA).unwrap()["Status"] = json!("running")),
        ));
        let done = settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert_eq!((done.stopped.len(), done.left.len()), (1, 0), "{done:?}");
        assert_eq!(held_state(&state), [row(SIA, "exited", "no")]);
    }

    /// While Docker may start a gated container by itself, being down says that the user
    /// stopped it. The guard is told so before the hold takes that sign away. When it cannot
    /// be, the policy stays.
    #[tokio::test]
    async fn a_hold_keeps_the_stop_of_the_user() {
        for (case, gated, status, policy, error, told) in [
            ("stopped", true, "exited", "unless-stopped", "", 1),
            ("not known", true, "a new word", "unless-stopped", "", 1),
            ("failed", true, "exited", "unless-stopped", "no space", 0),
            ("held before", true, "exited", "no", "", 0),
            ("not gated", false, "exited", "unless-stopped", "", 0),
        ] {
            let (engine, state, direct, _dir) = hold_mock(&[(SIA, status, policy)]).await;
            state.lock().unwrap().containers.get_mut(SIA).unwrap()["StateError"] = json!(error);
            if told == 1 {
                let done = settle(&engine, &state, &direct, gated, true).await.unwrap();
                assert!(
                    done.left.iter().any(|l| l.contains("disk full")),
                    "{done:?}"
                );
                assert_eq!(held_state(&state)[0].2, policy, "{case}");
            }
            settle(&engine, &state, &direct, gated, false)
                .await
                .unwrap();
            let note = format!("NOTE {SIA} true");
            assert_eq!(requests_with(&state, &note), told, "{case}");
            assert_eq!(held_state(&state)[0].2, "no", "{case}");
            let lines = state.lock().unwrap().requests.clone();
            let at = |pat: &str| lines.iter().position(|l| l.contains(pat));
            assert!(told == 0 || at(&note) < at("/update"), "{case}: {lines:?}");
        }
    }

    /// Docker answers a change of the policy as done and still shows the old one. That is
    /// named, both ways, and the mark stays until Docker shows it.
    #[tokio::test]
    async fn a_policy_counts_only_when_docker_shows_it() {
        let (engine, state, direct, _dir) = hold_mock(&[(SIA, "exited", "unless-stopped")]).await;
        for (allowed, now, then) in [
            (false, "unless-stopped", "no"),
            (true, "no", "unless-stopped"),
        ] {
            if allowed {
                direct.allow();
            }
            state.lock().unwrap().update_ignored_once = true;
            let done = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(done.left.len(), 1, "{done:?}");
            assert!(done.left[0].contains("did not change"), "{done:?}");
            assert_eq!(held_state(&state)[0].2, now);
            assert!(!engine.holds.is_empty(), "allowed {allowed}");
            let done = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(done, DirectSettled::default());
            assert_eq!(held_state(&state)[0].2, then);
        }
        assert!(engine.holds.is_empty());
    }

    /// A listing that leaves something out proves nothing about the containers it does not
    /// have, and one that Docker still knows by its ID is not gone.
    #[tokio::test]
    async fn an_incomplete_listing_takes_no_mark_away() {
        let cancel = CancellationToken::new();
        let (engine, state, direct, _dir) = hold_mock(&[(SIA, "exited", "unless-stopped")]).await;
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        // Docker has it, and does not list it.
        state.lock().unwrap().containers.get_mut(SIA).unwrap()["Unlisted"] = json!(true);
        let found = engine.direct_slugs(true, cancel.clone()).await.unwrap();
        assert_eq!(found.left, ["id-0 (Docker does not list this container)"]);
        assert!(!engine.holds.is_empty(), "not listed");
        // One without labels: it could be any.
        {
            let mut g = state.lock().unwrap();
            let mut c = desktop_container("id-9", "other", "sha256:old", "exited");
            c["Labels"] = json!({});
            g.containers = BTreeMap::from([("other".to_owned(), c)]);
        }
        let found = engine.direct_slugs(true, cancel.clone()).await.unwrap();
        assert_eq!(found.left, ["other (Docker did not say its labels)"]);
        assert!(!engine.holds.is_empty(), "one without labels");

        // Marks that cannot be read are told, and no container is taken for one that has one.
        let (engine, _state, _, dir) = hold_mock(&[(SIA, "exited", "no")]).await;
        let policy = dir.path().join("policy");
        std::fs::create_dir_all(&policy).unwrap();
        std::fs::write(policy.join(endpoint_key(&engine)), b"").unwrap();
        let found = engine.direct_slugs(false, cancel).await.unwrap();
        assert_eq!(found.slugs.get("sia-hostd"), Some(&false));
        assert_eq!(found.left.len(), 1, "{found:?}");
    }

    /// Nobody can say whether it may run: nothing changes, and it is named.
    #[tokio::test]
    async fn a_pass_without_an_answer_changes_nothing() {
        let have = [(SIA, "running", "unless-stopped")];
        for code in ["setting_unknown", "route_unknown"] {
            let (engine, state, direct, _dir) = hold_mock(&have).await;
            direct.refuse(code);
            let done = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!((done.stopped.len(), done.left.len()), (0, 1), "{done:?}");
            assert_eq!(requests_with(&state, "POST"), 0);
        }
    }

    /// The decision is asked for again after the policy: allowed by then, nothing stops.
    #[tokio::test]
    async fn a_hold_asks_again_before_it_stops() {
        let (engine, state, direct, _dir) = hold_mock(&[(SIA, "running", "unless-stopped")]).await;
        let direct = Arc::new(direct);
        state.lock().unwrap().allow_from = Some(("/update".into(), Arc::clone(&direct)));
        let done = settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert_eq!(done, DirectSettled::default());
        assert_eq!(requests_with(&state, "/stop"), 0);
        // The next pass gives the policy back.
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert_eq!(held_state(&state), [row(SIA, "running", "unless-stopped")]);
    }

    /// A mark goes only when a complete listing of the same engine does not have its
    /// container. Without marks and without a reason to look, Docker is not asked.
    #[tokio::test]
    async fn marks_go_only_with_their_container() {
        let cancel = CancellationToken::new();
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "exited", "unless-stopped")]).await;
        assert!(
            engine
                .direct_slugs(false, cancel.clone())
                .await
                .unwrap()
                .slugs
                .is_empty()
        );
        assert_eq!(requests_with(&state, ""), 0);
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        state.lock().unwrap().containers.clear();

        for broken in ["refused", "over the limit"] {
            {
                let mut g = state.lock().unwrap();
                let list = Some("/containers/json".to_owned());
                if broken == "refused" {
                    g.refuse_once = list;
                } else {
                    g.huge_once = list;
                }
            }
            let err = engine.direct_slugs(true, cancel.clone()).await;
            assert!(err.is_err(), "{broken}: {err:?}");
            assert!(!engine.holds.is_empty(), "{broken}");
        }

        let (other, _state, _, _dir) = hold_mock(&[]).await;
        other.set_holds_dir(dir.path());
        other.direct_slugs(true, cancel.clone()).await.unwrap();
        assert!(!engine.holds.is_empty(), "another engine");

        // A mark that cannot be removed is still open.
        let endpoint = endpoint_key(&engine);
        let mark = dir.path().join("policy").join(endpoint).join("id-0");
        std::fs::remove_file(&mark).unwrap();
        std::fs::create_dir(&mark).unwrap();
        let found = engine.direct_slugs(true, cancel.clone()).await.unwrap();
        assert_eq!(found.left.len(), 1, "{found:?}");
        assert!(found.left[0].contains("remove"), "{found:?}");
        std::fs::remove_dir(&mark).unwrap();
        std::fs::write(&mark, b"").unwrap();

        let found = engine.direct_slugs(true, cancel).await.unwrap();
        assert_eq!(found, DirectServices::default());
        assert!(engine.holds.is_empty());
    }

    /// Only direct containers of this app are looked at, and only of the service that is held.
    #[tokio::test]
    async fn a_hold_leaves_other_containers_alone() {
        let (engine, state, direct, _dir) = hold_mock(&[
            (SIA, "exited", "no"),
            ("proxied", "running", "unless-stopped"),
            ("other", "running", "unless-stopped"),
            ("foreign", "running", "unless-stopped"),
        ])
        .await;
        {
            let mut g = state.lock().unwrap();
            g.containers.get_mut("proxied").unwrap()["Labels"]["cashpilot.proxy"] = json!("7");
            g.containers.get_mut("foreign").unwrap()["Labels"] = json!({ "owner": "other" });
        }
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        state.lock().unwrap().containers.get_mut("other").unwrap()["Labels"]["cashpilot.service"] =
            json!("other");
        let quiet = |_: &str, _: bool| Ok(false);
        let hold = DirectHold {
            direct: &direct,
            gated: false,
            stop_timeout_secs: 1,
            mark_stopped: &quiet,
            step: HoldStep::Policy,
        };
        let cancel = CancellationToken::new();
        let found = engine.direct_slugs(true, cancel.clone()).await.unwrap();
        let slugs: Vec<_> = found.slugs.keys().collect();
        assert_eq!(slugs, ["other", "sia-hostd"]);
        assert!(found.left.is_empty(), "{found:?}");
        for step in [HoldStep::Policy, HoldStep::Stop] {
            let hold = DirectHold { step, ..hold };
            engine
                .settle_direct(&held, "sia-hostd", hold, cancel.clone())
                .await
                .unwrap();
        }
        assert_eq!(requests_with(&state, "POST"), 0);
    }

    /// A start by hand first looks for what the last deploy left, and lists all containers.
    #[tokio::test]
    async fn an_allowed_action_makes_these_requests_and_no_more() {
        for (what, status, want) in PINNED {
            let (engine, state, direct, _dir) = direct_mock(status).await;
            let done = match what {
                "deploy" => deploy_gated(&engine, &direct_spec(1), direct.gate())
                    .await
                    .map(drop),
                "checked update" => {
                    state.lock().unwrap().image_id = Some("sha256:new".into());
                    deploy_gated(&engine, &update_spec(), direct.gate())
                        .await
                        .map(drop)
                }
                "start, its network is gone" => {
                    state.lock().unwrap().start_missing = Some("network net-old not found".into());
                    by_hand(&engine, "start", 1, direct.gate()).await
                }
                "stop, refused" => {
                    state.lock().unwrap().refuse_once = Some("/stop".into());
                    by_hand(&engine, "stop", 1, direct.gate()).await
                }
                _ => by_hand(&engine, what, 1, direct.gate()).await,
            };
            assert_eq!(done.is_err(), what.contains(','), "{what}: {done:?}");
            let mut made: Vec<String> = state
                .lock()
                .unwrap()
                .requests
                .iter()
                .map(|r| r.replace("/v1.45", "").replace("old-1", SIA))
                .collect();
            // The check period looks as often as its time allows.
            made.dedup_by(|a, b| a == b && a.ends_with("/cid-0001/json"));
            assert_eq!(made, want, "{what}");
        }
    }

    /// The container's name stands for its ID here.
    const PINNED: [(&str, &str, &[&str]); 7] = [
        (
            "deploy",
            "running",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /info",
                "POST /images/create",
                "GET /images/ghcr.io%2Fsia%2Fhostd%3A2/json",
                "GET /images/ghcr.io%2Fsia%2Fhostd%3A2/json",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "POST /containers/cashpilot-sia-hostd/stop",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/rename",
                "POST /containers/create",
                "GET /containers/cid-0001/json",
                "POST /containers/cid-0001/start",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/stop",
                "GET /containers/cashpilot-sia-hostd/json",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "DELETE /containers/cashpilot-sia-hostd",
                "GET /containers/json",
            ],
        ),
        (
            "start",
            "exited",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/start",
            ],
        ),
        (
            "restart",
            "running",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/restart",
            ],
        ),
        (
            "stop",
            "running",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/stop",
            ],
        ),
        (
            "stop, refused",
            "running",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/stop",
                "GET /containers/cashpilot-sia-hostd/json",
            ],
        ),
        (
            "start, its network is gone",
            "exited",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/start",
            ],
        ),
        (
            "checked update",
            "running",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
                "GET /info",
                "POST /images/create",
                "GET /images/ghcr.io%2Fsia%2Fhostd%3A2/json",
                "GET /images/ghcr.io%2Fsia%2Fhostd%3A2/json",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "GET /containers/cashpilot-sia-hostd-replaced/json",
                "POST /containers/cashpilot-sia-hostd/stop",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/rename",
                "POST /containers/create",
                "GET /containers/cid-0001/json",
                "POST /containers/cid-0001/start",
                "GET /containers/cid-0001/json",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "POST /containers/cashpilot-sia-hostd/stop",
                "GET /containers/cashpilot-sia-hostd/json",
                "GET /containers/json",
                "GET /containers/cashpilot-sia-hostd/json",
                "DELETE /containers/cashpilot-sia-hostd",
                "GET /containers/json",
                "DELETE /images/sha256%3Aold",
            ],
        ),
    ];

    /// The record of an unfinished deploy: its old container ran before it, and it made `new-1`.
    fn leave_open(engine: &DockerEngine) {
        engine.settling.write(SIA, &open_deploy(true)).unwrap();
    }

    /// What the app does when the user removes `sia-hostd` and keeps its data.
    async fn remove_by_user(engine: &DockerEngine) -> Result<(), ContainerError> {
        remove_noting(engine, QUIET).await
    }

    async fn remove_noting(
        engine: &DockerEngine,
        note: StopNote<'_>,
    ) -> Result<(), ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let plan = engine
            .plan_removal("sia-hostd", None, cancel.clone())
            .await?;
        let session = engine.open_session(cancel.clone()).await?;
        for n in session.copies("sia-hostd", cancel.clone()).await? {
            session
                .not_wanted(&held, "sia-hostd", n, note, cancel.clone())
                .await?;
            session
                .remove_copy(&held, "sia-hostd", n, 1, &[], None, cancel.clone())
                .await?;
        }
        let mut opts = RemoveOptions::default();
        opts.stop_timeout_secs = Some(1);
        session
            .not_wanted(&held, "sia-hostd", 1, note, cancel.clone())
            .await?;
        session.remove(&held, &plan, 1, opts, cancel).await
    }

    fn ids(state: &Arc<Mutex<MockDaemonState>>) -> BTreeMap<String, String> {
        let g = state.lock().unwrap();
        g.containers
            .iter()
            .map(|(name, c)| (name.clone(), c["Id"].as_str().unwrap().to_owned()))
            .collect()
    }

    /// The answer to a create does not arrive, and another container has the name. That one
    /// stays, and so does the old one, and the deploy is not finished.
    #[tokio::test]
    async fn a_lost_create_answer_is_no_proof_of_who_has_the_name() {
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.create_makes = Some(desktop_container("other-1", SIA, "sha256:x", "created"));
            g.create_cut_once = true;
        }
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap_err();
        let both = BTreeMap::from([
            (SIA.to_owned(), "other-1".to_owned()),
            (format!("{SIA}-replaced"), "old-1".to_owned()),
        ]);
        assert_eq!(ids(&state), both);
        assert_eq!(requests_with(&state, "DELETE /"), 0);
        assert!(engine.settling.pending(SIA));
    }

    /// The old container is known by its ID. That it does not have our labels, for example
    /// because it was made by hand, does not cost it its way back.
    #[tokio::test]
    async fn an_old_container_without_our_labels_comes_back() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        let aside = format!("{SIA}-replaced");
        state.lock().unwrap().containers.get_mut(&aside).unwrap()["Labels"] = json!({});
        recover(&engine, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "running");
        assert!(!engine.settling.pending(SIA));
    }

    /// Somebody renamed the container that an unfinished deploy made. The note proves what it is,
    /// so it goes under any name before the old one runs again.
    #[tokio::test]
    async fn a_replacement_with_another_name_goes_too() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        give_name(&mut state.lock().unwrap(), SIA, "renamed");
        let (note, _) = recover(&engine, open_gate()).await.unwrap();
        assert!(note.contains("Undid the last deploy"), "{note}");
        assert_only_the_old_one(&state, "running");
        assert_eq!(state.lock().unwrap().most_running, 1);
        assert!(!engine.settling.pending(SIA));
    }

    /// A container that is paused is up, also when Docker says that only by its status. It is
    /// stopped before it gives its name away.
    #[tokio::test]
    async fn a_paused_container_is_stopped_before_it_is_set_aside() {
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            let c = g.containers.get_mut(SIA).unwrap();
            c["Status"] = json!("paused");
            c["NoRunning"] = json!(true);
            g.once = Some((
                "/old-1/stop".into(),
                Box::new(|g| {
                    let c = g.containers.get_mut(SIA).unwrap();
                    c["NoRunning"] = json!(false);
                }),
            ));
        }
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap();
        let g = state.lock().unwrap();
        let sent = |what: &str| g.requests.iter().position(|r| r.ends_with(what));
        assert!(sent("/old-1/stop").is_some(), "{:?}", g.requests);
        assert!(sent("/old-1/stop") < sent("/old-1/rename"));
    }

    /// The listing leaves out the label that tells whose a container is. It is named, not
    /// passed over.
    #[tokio::test]
    async fn a_container_whose_owner_is_not_said_is_named() {
        let (engine, state, _direct, _dir) = hold_mock(&[(SIA, "running", "no")]).await;
        state.lock().unwrap().containers.get_mut(SIA).unwrap()["Labels"]
            .as_object_mut()
            .unwrap()
            .remove(LABEL_RUNTIME);
        let found = engine.direct_slugs(true, CancellationToken::new()).await;
        let found = found.unwrap();
        assert_eq!(found.left.len(), 1, "{found:?}");
        assert!(found.left[0].starts_with(SIA), "{found:?}");
    }

    /// A direct container with the label of a proxied copy would be on no list of direct ones.
    /// Neither the spec nor the image can give it one, and nothing is touched.
    #[tokio::test]
    async fn a_direct_container_never_gets_the_label_of_a_proxied_one() {
        for (image, label, value) in [
            (false, LABEL_ROLE, "earner"),
            (false, LABEL_PROXY, "7"),
            (true, LABEL_ROLE, "earner"),
            (true, LABEL_PROXY, "7"),
            (true, LABEL_INSTANCE, "2"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let mut spec = direct_spec(1);
            if image {
                let labels = BTreeMap::from([(label.to_owned(), value.to_owned())]);
                state.lock().unwrap().image_labels = Some(labels);
            } else {
                spec.labels.insert(label.into(), value.into());
            }
            let err = deploy_gated(&engine, &spec, open_gate()).await;
            let err = err.unwrap_err().to_string();
            assert!(err.contains("Nothing was changed"), "{label}: {err}");
            assert_only_the_old_one(&state, "running");
            assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
        }
    }

    /// It started while the hold changed its restart policy, and Docker did not change that.
    /// The same pass stops it all the same.
    #[tokio::test]
    async fn a_hold_stops_what_started_while_its_policy_did_not_change() {
        let have = [(SIA, "exited", "unless-stopped")];
        let (engine, state, direct, _dir) = hold_mock(&have).await;
        state.lock().unwrap().once = Some((
            "/update".into(),
            Box::new(|g| {
                g.containers.get_mut(SIA).unwrap()["Status"] = json!("running");
                g.update_ignored_once = true;
            }),
        ));
        let done = settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert_eq!(done.left.len(), 1, "{done:?}");
        assert_eq!(done.stopped.len(), 1, "{done:?}");
        assert_eq!(held_state(&state)[0].1, "exited");
    }

    /// The folder of the open stops cannot be read. The hold says so, once, and takes no
    /// container for one that it stopped.
    #[tokio::test]
    async fn open_stops_that_cannot_be_read_are_told() {
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "exited", "no")]).await;
        std::fs::write(dir.path().join("stops"), b"").unwrap();
        direct.allow();
        let found = engine.direct_slugs(false, CancellationToken::new()).await;
        let found = found.unwrap();
        assert_eq!(found.left.len(), 1, "{found:?}");
        settle(&engine, &state, &direct, true, false).await.unwrap();
        assert_eq!(requests_with(&state, "NOTE"), 0);
        assert!(engine.open_stops().is_err(), "the guard starts nothing");
    }

    /// A folder that is a link to nowhere has marks that cannot be read, not none.
    #[cfg(unix)]
    #[tokio::test]
    async fn marks_behind_a_link_to_nowhere_are_not_none() {
        for folder in ["stops", "policy"] {
            let (engine, _state, _direct, dir) = hold_mock(&[(SIA, "exited", "no")]).await;
            assert!(engine.holds.is_empty());
            let link = dir.path().join(folder);
            let _ = std::fs::remove_dir_all(&link);
            std::os::unix::fs::symlink(dir.path().join("gone"), &link).unwrap();
            let err = engine.holds.all().1.join(", ");
            assert!(err.contains(folder), "{err}");
        }
    }

    /// The way out that the message names: the user removes the service, keeps its data, and
    /// deploys it again.
    #[tokio::test]
    async fn a_removal_ends_a_deploy_that_cannot_be_undone() {
        for other in [false, true] {
            let (engine, state, _handle, dir) = update_mock().await;
            set_aside(&state, "running");
            std::fs::write(dir.path().join(SIA), b"").unwrap();
            if other {
                state.lock().unwrap().containers.get_mut(SIA).unwrap()["Labels"][LABEL_SERVICE] =
                    json!("different");
            }
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            let removed = remove_by_user(&engine).await;
            assert!(state.lock().unwrap().volumes_deleted.is_empty());
            if other {
                // The container of another service under the name stays.
                assert_eq!(ids(&state).get(SIA).unwrap(), "new-1");
                continue;
            }
            removed.unwrap();
            assert!(ids(&state).is_empty());
            for _ in 0..2 {
                deploy_gated(&engine, &direct_spec(1), open_gate())
                    .await
                    .unwrap();
                assert_eq!(ids(&state).len(), 1);
            }
        }
    }

    /// Docker does not say the ID of the container. Nothing is sent that names it.
    #[tokio::test]
    async fn a_container_without_an_id_is_not_acted_on() {
        for what in ["start", "restart", "stop"] {
            let (engine, state, _direct, _dir) = direct_mock("exited").await;
            state.lock().unwrap().containers.get_mut(SIA).unwrap()["Id"] = json!("");
            by_hand(&engine, what, 1, open_gate()).await.unwrap_err();
            assert_eq!(requests_with(&state, "POST /"), 0, "{what}");
        }
    }

    /// No record, and the container under the name never started: nothing proves which of the
    /// two is the one to keep.
    #[tokio::test]
    async fn an_unstarted_container_without_a_record_is_kept() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "created");
        let before = ids(&state);
        recover(&engine, open_gate()).await.unwrap_err();
        assert_eq!(ids(&state), before);
        assert_eq!(requests_with(&state, "DELETE /"), 0);
    }

    /// Something shows that a deploy did not finish, but Docker does not say whose the container
    /// that was set aside is. It can be the old one, so nothing may be deployed over it. One
    /// with labels of somebody else is not.
    #[tokio::test]
    async fn a_set_aside_container_that_nobody_claims_stops_the_deploy() {
        for (labels, stops) in [(json!({}), true), (json!({"made.by": "hand"}), false)] {
            let (engine, state, _handle, dir) = update_mock().await;
            std::fs::write(dir.path().join(SIA), b"").unwrap();
            set_aside(&state, "running");
            state
                .lock()
                .unwrap()
                .containers
                .get_mut(&format!("{SIA}-replaced"))
                .unwrap()["Labels"] = labels.clone();
            let before = ids(&state);
            let done = recover(&engine, open_gate()).await;
            assert_eq!(done.is_err(), stops, "{labels}: {done:?}");
            assert_eq!(ids(&state), before);
        }
    }

    /// Another container takes the name while the replacement is removed. It stays, the old one
    /// is not started, and the deploy is not finished.
    #[tokio::test]
    async fn a_name_that_changes_hands_after_the_list_stops_the_undo() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        state.lock().unwrap().once = Some((
            "DELETE /v1.45/containers/new-1".to_owned(),
            Box::new(|g| {
                give_name(g, SIA, "moved");
                let holder = desktop_container("new-2", SIA, "sha256:new", "exited");
                g.containers.insert(SIA.to_owned(), holder);
            }),
        ));
        let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
        assert!(err.contains("another container has that name now"), "{err}");
        let left = [
            (format!("{SIA}-replaced"), "old-1"),
            (SIA.to_owned(), "new-2"),
        ];
        assert_eq!(ids(&state), left.map(|(n, id)| (n, id.to_owned())).into());
        assert_eq!(requests_with(&state, "/start"), 0);
        assert!(engine.settling.pending(SIA));
    }

    /// The old container has run again since the deploy, so somebody else stopped it. It gets its
    /// name back and stays down.
    #[tokio::test]
    async fn an_old_container_that_ran_since_is_not_started() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        state
            .lock()
            .unwrap()
            .containers
            .get_mut(&format!("{SIA}-replaced"))
            .unwrap()["StartedAt"] = json!("after the deploy");
        recover(&engine, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "exited");
        assert_eq!(requests_with(&state, "/start"), 0);
    }

    /// The user stops the service while a deploy of it is not finished: its undo leaves the old
    /// container down. Started again by the user, it runs after the undo.
    #[tokio::test]
    async fn an_undo_follows_the_last_wish_of_the_user() {
        for (wishes, after) in [
            (&["stop"][..], "exited"),
            (&["stop", "start"], "running"),
            (&["stop", "restart"], "running"),
            (&["stop", "start", "stop"], "exited"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            set_aside(&state, "running");
            leave_open(&engine);
            for what in wishes {
                by_hand(&engine, what, 1, open_gate()).await.unwrap();
            }
            recover(&engine, open_gate()).await.unwrap();
            assert_only_the_old_one(&state, after);
        }
    }

    /// While a copy is stopped, another container takes its name. The removal is for the one
    /// that was looked at.
    #[tokio::test]
    async fn a_removed_copy_is_the_one_that_was_looked_at() {
        let (engine, state, _handle, _dir) = update_mock().await;
        let name = container_name("sia-hostd", 2);
        let mut copy = desktop_container("copy-2", &name, "sha256:old", "running");
        copy["Labels"][LABEL_INSTANCE] = json!("2");
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(name.clone(), copy);
            let name = name.clone();
            g.once = Some((
                "/stop".to_owned(),
                Box::new(move |g| {
                    let mut moved = g.containers.remove(&name).unwrap();
                    moved["Name"] = json!("/moved");
                    g.containers.insert("moved".to_owned(), moved);
                    let mut other = desktop_container("other-1", &name, "sha256:x", "running");
                    other["Labels"] = json!({});
                    g.containers.insert(name, other);
                }),
            ));
        }
        let cancel = CancellationToken::new();
        let session = engine.open_session(cancel.clone()).await.unwrap();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let _ = session
            .remove_copy(&held, "sia-hostd", 2, 1, &[], None, cancel)
            .await;
        assert_eq!(ids(&state).get(&name).unwrap(), "other-1");
        assert_eq!(state.lock().unwrap().containers[&name]["Status"], "running");
    }

    /// Two Docker endpoints have a container of the same name. A deploy on one is no news for
    /// the other.
    #[tokio::test]
    async fn an_open_deploy_belongs_to_its_endpoint() {
        let (first, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&first);
        let (other, its, _handle_other) = start_mock_daemon().await;
        its.lock().unwrap().daemon_id = Some("another".into());
        other.set_settling_dir(dir.path().to_path_buf());
        deploy_gated(&other, &direct_spec(1), open_gate())
            .await
            .unwrap();
        recover(&first, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "running");
    }

    /// The start failed, the new container could not be removed, and Docker does not say the ID
    /// of the old one. Both are there, so the deploy is not finished.
    #[tokio::test]
    async fn an_undo_that_is_not_complete_stays_open() {
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.start_error = Some("port in use".into());
            g.refuse_delete_once = Some("cid-0001".into());
            g.once = Some((
                "/cid-0001/start".into(),
                Box::new(|g| {
                    let aside = format!("{SIA}-replaced");
                    g.containers.get_mut(&aside).unwrap()["Id"] = json!("");
                }),
            ));
        }
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap_err();
        assert_eq!(state.lock().unwrap().containers.len(), 2);
        assert!(engine.settling.pending(SIA));
    }

    /// The guard could not be told, and then the stop failed. The container still runs, so
    /// there is no stop to tell of.
    #[tokio::test]
    async fn a_stop_that_failed_leaves_no_note() {
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "running", "no")]).await;
        state.lock().unwrap().stop_fails = Some((500, "stop failed".to_owned()));
        let done = settle(&engine, &state, &direct, true, true).await.unwrap();
        assert!(!done.left.is_empty(), "{done:?}");
        assert_eq!(held_state(&state)[0].1, "running");
        assert_eq!(engine.open_stops(), Ok(BTreeSet::new()));
        let later = later_start(&engine, &dir);
        assert_eq!(later.open_stops(), Ok(BTreeSet::new()));
    }

    /// The old container is gone. Whatever the record says, the one that is left stays.
    #[tokio::test]
    async fn the_last_copy_never_goes_by_itself() {
        let aside = format!("{SIA}-replaced");
        // In a recovery.
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        state.lock().unwrap().containers.remove(&aside);
        for _ in 0..2 {
            let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
            assert!(err.contains("previous container is gone"), "{err}");
            assert!(engine.settling.pending(SIA));
        }
        assert_eq!(
            ids(&state),
            BTreeMap::from([(SIA.to_owned(), "new-1".to_owned())])
        );
        assert_eq!(requests_with(&state, "DELETE /"), 0);
        // A deploy by the user ends it. One that fails says what is not known.
        state.lock().unwrap().refuse_once = Some("/stop".to_owned());
        let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
        let err = err.unwrap_err().to_string();
        assert!(err.contains("previous container is gone"), "{err}");
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap();
        assert!(!engine.settling.pending(SIA));

        // In the deploy itself.
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.start_error = Some("port in use".into());
            g.once = Some((
                "/cid-0001/start".into(),
                Box::new(move |g| drop(g.containers.remove(&aside))),
            ));
        }
        let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
        let err = err.unwrap_err().to_string();
        assert_eq!(
            ids(&state),
            BTreeMap::from([(SIA.to_owned(), "cid-0001".to_owned())]),
            "{err}"
        );
    }

    /// The same Docker with its address written in another way: the open deploy is found.
    #[tokio::test]
    async fn an_open_deploy_is_found_however_the_address_is_written() {
        let (engine, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        let mut endpoint = engine.endpoint().unwrap();
        endpoint.given.push('/');
        endpoint.target = host::parse_host_uri(&endpoint.given, None).unwrap();
        let later = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        later.set_settling_dir(dir.path().to_path_buf());
        recover(&later, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "running");
    }

    /// The old container was down at the first look, and somebody starts it after that. It is
    /// stopped before it gives its name away, and when that fails it is not replaced.
    #[tokio::test]
    async fn an_old_container_that_starts_after_the_look_is_stopped() {
        for refused in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.containers.get_mut(SIA).unwrap()["Status"] = json!("exited");
                if refused {
                    g.stop_fails = Some((500, "stop failed".to_owned()));
                }
                // After the look at the old one comes the one at the name that it will get.
                g.once = Some((
                    format!("{SIA}/json"),
                    Box::new(|g| {
                        g.once = Some((
                            format!("{SIA}-replaced/json"),
                            Box::new(|g| {
                                g.containers.get_mut(SIA).unwrap()["Status"] = json!("running");
                            }),
                        ));
                    }),
                ));
            }
            let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            assert_eq!(done.is_err(), refused, "{done:?}");
            let g = state.lock().unwrap();
            assert_eq!((g.most_running, g.containers.len()), (1, 1));
            let id = if refused { "old-1" } else { "cid-0001" };
            assert_eq!(g.containers[SIA]["Id"], json!(id));
            assert_eq!(g.containers[SIA]["Status"], json!("running"));
        }
    }

    const UNNAMED: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A container of `sia-hostd` with these labels, and with the volumes `(name, path)` only.
    fn container_with(
        id: &str,
        name: &str,
        labels: &[(&str, &str)],
        has: &[(&str, &str)],
    ) -> Value {
        let mut c = desktop_container(id, name, "sha256:old", "running");
        for (label, value) in labels {
            c["Labels"][label] = json!(value);
        }
        let mount = |(name, path): &(&str, &str)| json!({"Type": "volume", "Name": name, "Destination": path, "RW": true});
        c["Mounts"] = has.iter().map(mount).collect();
        c
    }

    /// `sia-hostd` as every kind of container that a removal takes, each with a volume.
    fn every_kind(state: &Arc<Mutex<MockDaemonState>>) {
        let copy = [(LABEL_INSTANCE, "2")];
        let attempt = [(LABEL_ATTEMPT, "attempt-1")];
        let earner = [(LABEL_PROXY, "7")];
        let tunnel = [(LABEL_PROXY, "7"), (LABEL_ROLE, ROLE_TUNNEL)];
        let mut g = state.lock().unwrap();
        g.containers = [
            ("svc", SIA, &[][..], ("main", "/data")),
            (
                "aside",
                "cashpilot-sia-hostd-replaced",
                &[],
                (UNNAMED, "/keys"),
            ),
            ("copy", "cashpilot-sia-hostd-2", &copy, ("main-2", "/data")),
            (
                "copy-aside",
                "cashpilot-sia-hostd-2-replaced",
                &copy,
                ("old-2", "/data"),
            ),
            ("noted", "elsewhere", &attempt, ("noted-v", "/data")),
            ("earner", "p-earner", &earner, ("earner-v", "/data")),
            ("tunnel", "p-tunnel", &tunnel, (&UNNAMED[..63], "/login")),
        ]
        .into_iter()
        .map(|(id, name, labels, has)| (name.to_owned(), container_with(id, name, labels, &[has])))
        .collect();
    }

    /// The plan reads each container that the removal takes, so what stays and what goes is said
    /// for all of them, and an answer about one of them covers no other.
    #[tokio::test]
    async fn a_plan_reads_every_container_that_the_removal_takes() {
        use cashpilot_desktop_app::TakenRole::*;
        let (engine, state, _handle, _dir) = update_mock().await;
        every_kind(&state);
        let mut note = open_deploy(true);
        note.old = "aside".to_owned();
        engine.settling.write(SIA, &note).unwrap();
        let cancel = CancellationToken::new();
        let keys = BTreeMap::from([("/keys".to_owned(), "the identity".to_owned())]);
        let session = engine.open_session(cancel.clone()).await.unwrap();
        let plan = session.plan_removal("sia-hostd", Some(&keys), cancel.clone());
        let plan = plan.await.unwrap();
        let taken: Vec<_> = plan.taken.iter().map(|c| (c.id.as_str(), c.role)).collect();
        assert_eq!(
            taken,
            [
                ("svc", Service),
                ("aside", SetAside),
                ("noted", Noted),
                ("copy", Copy),
                ("copy-aside", CopySetAside),
                ("earner", ProxiedEarner),
                ("tunnel", Tunnel),
            ]
        );
        assert_eq!(plan.container_id, "svc");
        // The keys are on the set-aside one only.
        assert!(plan.has_critical(), "{plan:?}");
        assert_eq!(plan.left_when_kept.len(), 7);
        assert!(!plan.left_when_deleted.contains(&"main".to_owned()));

        // Each of them is part of what the user confirms.
        let whole = state.lock().unwrap().containers.clone();
        for name in whole.keys() {
            state.lock().unwrap().containers.remove(name);
            let less = session.plan_removal("sia-hostd", Some(&keys), cancel.clone());
            assert_ne!(less.await.unwrap().fingerprint, plan.fingerprint, "{name}");
            state.lock().unwrap().containers = whole.clone();
        }
        // An answer that Docker does not give is no answer.
        for name in whole.values().map(|c| c["Id"].as_str().unwrap()) {
            let at = match name {
                "svc" => SIA,
                "aside" => "cashpilot-sia-hostd-replaced",
                "copy" => "cashpilot-sia-hostd-2",
                "copy-aside" => "cashpilot-sia-hostd-2-replaced",
                id => id,
            };
            state.lock().unwrap().refuse_once = Some(format!("GET /v1.45/containers/{at}/json"));
            let plan = session.plan_removal("sia-hostd", Some(&keys), cancel.clone());
            assert!(plan.await.is_err(), "{name}");
            assert!(state.lock().unwrap().refuse_once.is_none(), "{name}");
        }
    }

    /// The volumes of a set-aside container go with it when the plan named it. Another one in its
    /// place stays, and so does the service. A tunnel takes the login of its proxy with it. The
    /// data of the earner stays.
    #[tokio::test]
    async fn unnamed_volumes_go_only_with_a_container_that_the_plan_named() {
        for named in [true, false] {
            let (engine, state, _handle, _dir) = update_mock().await;
            every_kind(&state);
            let cancel = CancellationToken::new();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let session = engine.open_session(cancel.clone()).await.unwrap();
            let none = BTreeMap::new();
            let plan = session.plan_removal("sia-hostd", Some(&none), cancel.clone());
            let plan = plan.await.unwrap();
            if !named {
                let mut g = state.lock().unwrap();
                let aside = g.containers.get_mut("cashpilot-sia-hostd-replaced");
                aside.unwrap()["Id"] = json!("another");
            }
            let mut opts = RemoveOptions::default();
            opts.delete_data = true;
            let proxied =
                session.remove_all_proxied(&held, "sia-hostd", Some(&plan), cancel.clone());
            proxied.await.unwrap();
            let done = session.remove(&held, &plan, 1, opts, cancel.clone()).await;
            let g = state.lock().unwrap();
            if named {
                done.unwrap();
                assert_eq!(g.deleted_with_volumes, ["tunnel", "aside", "svc"]);
                assert_eq!(g.volumes_deleted, ["main"]);
            } else {
                assert!(matches!(done, Err(ContainerError::Conflict(_))), "{done:?}");
                assert_eq!(g.deleted_with_volumes, ["tunnel"]);
                assert!(g.volumes_deleted.is_empty());
                assert_eq!(g.containers[SIA]["Status"], json!("running"));
            }
        }
    }

    /// [`every_kind`], and the gate of the tunnel.
    fn every_kind_and_a_gate(state: &Arc<Mutex<MockDaemonState>>) {
        every_kind(state);
        let mut g = state.lock().unwrap();
        g.containers.get_mut("p-tunnel").unwrap()["Labels"][LABEL_GATE] = json!("t7");
        let name = "cashpilot-tunnel-gate-t7";
        let mut gate = desktop_container("gate", name, "sha256:gate", "running");
        gate["Labels"] = json!({
            LABEL_MANAGED: "true", LABEL_RUNTIME: DESKTOP_RUNTIME_LABEL, LABEL_GATE_OF: "t7"
        });
        g.containers.insert(name.to_owned(), gate);
    }

    /// Another Docker client replaces a container, or adds one, after the user confirmed. The
    /// step that would take it is refused before it touches anything, whatever container it is.
    /// The rest of the plan is still what the user confirmed, and a new look and a new yes finish
    /// the removal. A deploy asks nobody, and there the same steps go on.
    #[tokio::test]
    async fn a_removal_takes_only_the_containers_that_were_confirmed() {
        let proxied = |id: &str, name: &str| container_with(id, name, &[(LABEL_PROXY, "8")], &[]);
        let copy = |id: &str, n: &str| {
            let name = format!("{SIA}-{n}");
            container_with(id, &name, &[(LABEL_INSTANCE, n)], &[])
        };
        let nothing = json!(null);
        // The container that is replaced or added, by its name, and the step that would take it.
        for (name, added, step) in [
            ("", &nothing, 0),
            ("p-earner", &nothing, 1),
            ("p-tunnel", &nothing, 1),
            ("cashpilot-tunnel-gate-t7", &nothing, 1),
            ("p-new", &proxied("new", "p-new"), 1),
            ("cashpilot-sia-hostd-2", &nothing, 2),
            ("cashpilot-sia-hostd-2-replaced", &nothing, 2),
            ("cashpilot-sia-hostd-3", &copy("new", "3"), 3),
            ("cashpilot-sia-hostd-replaced", &nothing, 4),
            ("elsewhere", &nothing, 4),
            (SIA, &nothing, 4),
        ] {
            for confirmed in [true, false] {
                let (engine, state, _handle, _dir) = update_mock().await;
                every_kind_and_a_gate(&state);
                engine.settling.write(SIA, &open_deploy(true)).unwrap();
                let cancel = CancellationToken::new();
                let locker = SlugLocker::new();
                let (held, _g) = locker.try_lock("sia-hostd").unwrap();
                let session = engine.open_session(cancel.clone()).await.unwrap();
                let none = BTreeMap::new();
                let plan = session.plan_removal("sia-hostd", Some(&none), cancel.clone());
                let plan = plan.await.unwrap();
                if !name.is_empty() {
                    let mut g = state.lock().unwrap();
                    let now = g.containers.entry(name.to_owned()).or_insert(added.clone());
                    now["Id"] = json!("of-another-client");
                }
                let shown = confirmed.then_some(&plan);
                for at in 1..=4 {
                    let before = ids(&state);
                    state.lock().unwrap().requests.clear();
                    let done = match at {
                        1 => {
                            let all = session.remove_all_proxied(
                                &held,
                                "sia-hostd",
                                shown,
                                cancel.clone(),
                            );
                            all.await.map(drop)
                        }
                        4 => {
                            let mut opts = RemoveOptions::default();
                            opts.stop_timeout_secs = Some(1);
                            session.remove(&held, &plan, 1, opts, cancel.clone()).await
                        }
                        n => {
                            session
                                .remove_copy(&held, "sia-hostd", n, 1, &[], shown, cancel.clone())
                                .await
                        }
                    };
                    let case = format!("{name:?}, confirmed {confirmed}, step {at}");
                    if at == 3 && step != 3 {
                        assert!(matches!(done, Err(ContainerError::NotFound(_))), "{case}");
                    } else if at == step && (confirmed || at == 4) {
                        assert_eq!(done, Err(api::removal_changed()), "{case}");
                        assert_eq!(ids(&state), before, "{case}");
                        for change in ["DELETE /", "/stop"] {
                            assert_eq!(requests_with(&state, change), 0, "{case}");
                        }
                    } else {
                        assert_eq!(done, Ok(()), "{case}");
                        assert_ne!(ids(&state), before, "{case}");
                    }
                }
                let left = ids(&state);
                let new_stays = left.values().any(|id| id == "of-another-client");
                assert_eq!(new_stays, step > 0 && (confirmed || step == 4), "{name}");
                if step == 0 {
                    assert!(left.is_empty(), "{left:?}");
                    continue;
                }
                // The user looks again and says yes to what is there now: that finishes it, also
                // when the steps before the refusal had removed their part.
                let plan = session.plan_removal("sia-hostd", Some(&none), cancel.clone());
                let plan = plan.await.unwrap();
                let shown = Some(&plan);
                let all = session.remove_all_proxied(&held, "sia-hostd", shown, cancel.clone());
                all.await.unwrap();
                for n in session.copies("sia-hostd", cancel.clone()).await.unwrap() {
                    session
                        .remove_copy(&held, "sia-hostd", n, 1, &[], shown, cancel.clone())
                        .await
                        .unwrap();
                }
                let opts = RemoveOptions::default();
                let done = session.remove(&held, &plan, 1, opts, cancel.clone()).await;
                assert!(
                    matches!(done, Ok(()) | Err(ContainerError::NotFound(_))),
                    "{name}: {done:?}"
                );
                assert!(ids(&state).is_empty(), "{name}: {:?}", ids(&state));
            }
        }
    }

    /// The container is gone when its volumes are deleted. So each one is tried, and those that
    /// stay are named. A missing volume driver is no proof that the data is gone.
    #[tokio::test]
    async fn every_volume_of_the_service_is_tried_and_those_left_are_named() {
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            let has = [("a", "/a"), ("b", "/b"), ("c", "/c"), ("gone", "/d")];
            g.containers =
                BTreeMap::from([(SIA.to_owned(), container_with("svc", SIA, &[], &has))]);
            g.refuse_volumes = vec!["a".to_owned()];
            let no_driver = "plugin \"nfs\" not found";
            g.volumes = BTreeMap::from([
                ("b".to_owned(), Some((404, no_driver))),
                ("gone".to_owned(), Some((404, "get gone: no such volume"))),
            ]);
        }
        let cancel = CancellationToken::new();
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let session = engine.open_session(cancel.clone()).await.unwrap();
        let none = BTreeMap::new();
        let plan = session.plan_removal("sia-hostd", Some(&none), cancel.clone());
        let plan = plan.await.unwrap();
        let mut opts = RemoveOptions::default();
        opts.delete_data = true;
        let done = session.remove(&held, &plan, 1, opts, cancel).await;
        let Err(ContainerError::VolumesLeft(left)) = done else {
            panic!("{done:?}");
        };
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left[0].starts_with("a (") && left[1].starts_with("b ("));
        let g = state.lock().unwrap();
        assert_eq!(g.volumes_deleted, ["c"]);
        assert!(g.containers.is_empty());
    }

    /// The report says which volumes are really there and which engine that is, or that nobody
    /// knows.
    #[tokio::test]
    async fn the_report_after_a_removal_is_what_docker_says() {
        let (engine, state, _handle) = start_mock_daemon().await;
        let there = BTreeMap::from([("a".to_owned(), None), ("b".to_owned(), None)]);
        state.lock().unwrap().volumes = there;
        let cancel = CancellationToken::new();
        let session = engine.open_session(cancel.clone()).await.unwrap();
        let ask = ["b", "gone", "a", "b"].map(str::to_owned);
        let report = session.removal_report(&ask, cancel.clone()).await;
        assert_eq!((report.checked, report.cli.as_str()), (true, "docker"));
        assert_eq!(report.volumes_present, ["b", "a"]);
        assert!(report.engine.starts_with("test-ctx (tcp://"), "{report:?}");
        state
            .lock()
            .unwrap()
            .volumes
            .insert("gone".to_owned(), Some((404, "plugin \"nfs\" not found")));
        let report = session.removal_report(&ask, cancel).await;
        assert!(!report.checked && report.volumes_present.is_empty());
    }

    /// Only the set-aside container is left. Its data is asked for like that of any other one,
    /// and what goes is what the preview showed.
    #[tokio::test]
    async fn a_lone_set_aside_container_is_removed_like_any_other() {
        let aside = format!("{SIA}-replaced");
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        for allowed in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            set_aside(&state, "running");
            state.lock().unwrap().containers.remove(SIA);
            let cancel = CancellationToken::new();
            let plan = engine.plan_removal("sia-hostd", None, cancel.clone());
            let plan = plan.await.unwrap();
            assert_eq!(plan.container_id, "old-1");
            assert!(plan.has_critical(), "{plan:?}");
            let mut opts = RemoveOptions::default();
            opts.delete_data = true;
            opts.allow_critical = allowed;
            let done = engine.remove(&held, &plan, 1, opts.clone(), cancel.clone());
            assert_eq!(done.await.is_ok(), allowed);
            {
                let g = state.lock().unwrap();
                assert_eq!(g.containers.contains_key(&aside), !allowed);
                assert_eq!(g.volumes_deleted.is_empty(), !allowed);
            }
            // Another one is there now than the one that was shown.
            set_aside(&state, "running");
            {
                let mut g = state.lock().unwrap();
                g.containers.remove(SIA);
                g.containers.get_mut(&aside).unwrap()["Id"] = json!("old-2");
            }
            opts.allow_critical = true;
            for plan in [
                plan,
                RemovalPlan {
                    container_id: String::new(),
                    ..Default::default()
                },
            ] {
                let plan = RemovalPlan {
                    slug: "sia-hostd".to_owned(),
                    ..plan
                };
                let done = engine.remove(&held, &plan, 1, opts.clone(), cancel.clone());
                assert!(matches!(done.await, Err(ContainerError::Conflict(_))));
            }
            assert_eq!(
                ids(&state),
                BTreeMap::from([(aside.clone(), "old-2".to_owned())])
            );
        }
    }

    /// The preview showed no container, or another one. The one that has the name now stays.
    #[tokio::test]
    async fn a_container_that_the_plan_did_not_show_stays() {
        let (engine, state, _handle, _dir) = update_mock().await;
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let before = ids(&state);
        assert!(before.contains_key(SIA), "{before:?}");
        for shown in ["", "another-one"] {
            let plan = RemovalPlan {
                slug: "sia-hostd".to_owned(),
                container_id: shown.to_owned(),
                ..Default::default()
            };
            let opts = RemoveOptions::default();
            let done = engine.remove(&held, &plan, 1, opts, CancellationToken::new());
            let done = done.await;
            assert!(matches!(done, Err(ContainerError::Conflict(_))), "{done:?}");
            assert_eq!(ids(&state), before);
        }
    }

    /// Copy 2 of one service and the service `…-2` have the same container name. The set-aside
    /// container of the one is not removed for the other, with or without one under the name.
    #[tokio::test]
    async fn a_set_aside_container_of_another_service_stays() {
        for beside in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let name = format!("{SIA}-2");
            let aside = format!("{name}-replaced");
            {
                let mut g = state.lock().unwrap();
                g.containers.clear();
                let mut old = desktop_container("old-1", &aside, "sha256:old", "exited");
                old["Labels"][LABEL_INSTANCE] = json!("2");
                g.containers.insert(aside.clone(), old);
                if beside {
                    let mut own = desktop_container("own-1", &name, "sha256:old", "running");
                    own["Labels"][LABEL_SERVICE] = json!("sia-hostd-2");
                    g.containers.insert(name, own);
                }
            }
            let cancel = CancellationToken::new();
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd-2").unwrap();
            let plan = engine.plan_removal("sia-hostd-2", None, cancel.clone());
            let plan = plan.await;
            assert_eq!(plan.is_ok(), beside);
            let plan = plan.unwrap_or(RemovalPlan {
                slug: "sia-hostd-2".to_owned(),
                ..RemovalPlan::default()
            });
            let opts = RemoveOptions::default();
            let done = engine.remove(&held, &plan, 1, opts, cancel.clone()).await;
            assert_eq!(done.is_ok(), beside, "{done:?}");
            assert_eq!(ids(&state), BTreeMap::from([(aside, "old-1".to_owned())]));
        }
    }

    /// The new container may still run after an undo that did not finish, so its wallet stays.
    /// Without an old container the same holds when the new one cannot be removed.
    #[tokio::test]
    async fn the_wallet_stays_while_the_new_container_may_run() {
        for old in [true, false] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.start_cut_once = true;
                if old {
                    g.once = Some((
                        "/start".to_owned(),
                        Box::new(|g| {
                            g.refuse_once = Some("GET /v1.45/containers/json".to_owned());
                        }),
                    ));
                } else {
                    g.containers.clear();
                    // The first container that is made is the helper for the file.
                    g.refuse_delete_once = Some("cid-0002".to_owned());
                }
            }
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let err = deploy_gated(&engine, &spec, open_gate()).await.unwrap_err();
            let err = err.to_string();
            let g = state.lock().unwrap();
            assert_eq!(g.containers[SIA]["Status"], json!("running"), "{err}");
            assert!(wallet_file(&g), "{err}");
            assert!(err.contains("may run"), "{err}");
            assert!(err.contains("stays in /data/hostd.yml"), "{err}");
            assert!(!err.contains("abandon"));
            assert!(engine.settling.pending(SIA));
        }
    }

    /// The tag gets another build between the look at the image and the creation. That build
    /// was never looked at, so it does not start, whatever the deploy is for.
    #[tokio::test]
    async fn a_build_that_nobody_looked_at_is_not_started() {
        let (engine, state, _handle, _dir) = update_mock().await;
        state.lock().unwrap().create_image_id = Some("sha256:later".to_owned());
        let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
        let err = err.unwrap_err().to_string();
        assert!(err.contains("moved to another build"), "{err}");
        assert_eq!(requests_with(&state, "cid-0001/start"), 0);
        assert_only_the_old_one(&state, "running");
    }

    /// A container that is part of a proxied copy has the name. A direct deploy leaves it alone
    /// and says why. One without labels was made by hand and is replaced.
    #[tokio::test]
    async fn a_deploy_does_not_take_a_container_with_another_role() {
        for label in [Some(LABEL_ROLE), Some(LABEL_PROXY), None] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                let labels = &mut g.containers.get_mut(SIA).unwrap()["Labels"];
                match label {
                    Some(label) => labels[label] = json!("7"),
                    None => *labels = json!({}),
                }
            }
            let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            assert_eq!(done.is_err(), label.is_some(), "{done:?}");
            if let Err(err) = done {
                assert!(err.to_string().contains("through a proxy"), "{err}");
                assert_only_the_old_one(&state, "running");
                assert_eq!(requests_with(&state, "/stop"), 0);
                assert!(!engine.settling.pending(SIA));
            }
        }
    }

    /// What a caller asks before it takes something down for a deploy.
    #[tokio::test]
    async fn an_image_that_no_deploy_takes_is_refused_before() {
        let (engine, state, _handle) = start_mock_daemon().await;
        let ask = async || {
            let mut spec = DeploySpec::default();
            spec.image = "repo:1".to_owned();
            let done = engine.prepare_image(&spec, CancellationToken::new()).await;
            done.map_err(|e| e.to_string())
        };
        assert_eq!(ask().await, Ok(()));
        let labels = BTreeMap::from([(LABEL_ROLE.to_owned(), "earner".to_owned())]);
        state.lock().unwrap().image_labels = Some(labels);
        assert!(ask().await.unwrap_err().contains(LABEL_ROLE));
        state.lock().unwrap().pull_error = Some("no such tag".to_owned());
        assert!(ask().await.unwrap_err().contains("no such tag"));
    }

    /// A note that names no Docker can be about another one. It goes only after an undo that
    /// used it, also when the app ends in between.
    #[tokio::test]
    async fn a_note_without_an_endpoint_goes_only_after_an_undo_that_used_it() {
        for used in [false, true] {
            let (engine, state, _handle, dir) = update_mock().await;
            set_aside(&state, "running");
            let note = dir.path().join(SIA);
            std::fs::write(&note, "").unwrap();
            if used {
                state.lock().unwrap().containers.remove(SIA);
                state.lock().unwrap().refuse_once = Some("/rename".to_owned());
                recover(&engine, open_gate()).await.unwrap_err();
                assert!(note.exists());
            } else {
                leave_open(&engine);
            }
            recover(&engine, open_gate()).await.unwrap();
            assert_only_the_old_one(&state, "running");
            assert_eq!(note.exists(), !used);
        }
    }

    /// The answer to the create is lost and Docker made more than was asked. All of it goes by its
    /// label before the old one starts. While Docker does not list it, nothing is changed.
    #[tokio::test]
    async fn the_old_container_stays_down_while_the_new_one_is_not_known() {
        for two in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.create_cut_once = true;
                g.once = Some((
                    "GET /v1.45/containers/json".to_owned(),
                    Box::new(move |g| {
                        give_name(g, SIA, "moved");
                        g.containers.get_mut("moved").unwrap()["Status"] = json!("running");
                        if two {
                            let mut copy = g.containers["moved"].clone();
                            copy["Id"] = json!("copy-1");
                            g.containers.insert("copy".to_owned(), copy);
                        } else {
                            g.refuse_once = Some("GET /v1.45/containers/json".to_owned());
                        }
                    }),
                ));
            }
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let err = err.unwrap_err().to_string();
            assert_eq!(engine.settling.pending(SIA), !two, "{err}");
            if two {
                assert_only_the_old_one(&state, "running");
                continue;
            }
            assert!(
                err.contains("refused once") && err.contains("may run"),
                "{err}"
            );
            let g = state.lock().unwrap();
            let old = &g.containers[&format!("{SIA}-replaced")];
            assert_eq!(old["Status"], json!("exited"));
            assert!(!g.requests.iter().any(|r| r.ends_with("/start")));
        }
    }

    /// An earlier deploy did not finish, and its record cannot be read. The user stops the
    /// service: that is done, and the user is told what may follow.
    #[tokio::test]
    async fn a_stop_says_when_the_open_deploy_cannot_be_read() {
        let (engine, state, _handle, dir) = update_mock().await;
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(SIA), "half a rec").unwrap();
        by_hand(&engine, "stop", 1, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "exited");
        let said = engine.take_warnings();
        assert!(
            said.len() == 1 && said[0].contains("may start again"),
            "{said:?}"
        );
        // Without a record there is nothing to say.
        std::fs::remove_file(folder.join(SIA)).unwrap();
        by_hand(&engine, "stop", 1, open_gate()).await.unwrap();
        assert!(engine.take_warnings().is_empty());
    }

    /// The old container has its name back. It starts by what Docker says of it, as in the fence.
    #[tokio::test]
    async fn the_old_container_starts_by_what_docker_says_of_it() {
        for (status, last, ran, starts, missing) in [
            ("dead", STARTED, true, true, ""),
            ("dead", "later", true, false, ""),
            ("exited", "", true, false, "did not say enough"),
            ("exited", "", false, false, ""),
            ("removing", STARTED, false, false, "did not say enough"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                let old = g.containers.get_mut(SIA).unwrap();
                old["Status"] = json!(status);
                old["StartedAt"] = json!(last);
            }
            engine.settling.write(SIA, &open_deploy(ran)).unwrap();
            let got = recover(&engine, open_gate()).await;
            let case = format!("{status}, {last:?}, ran {ran}: {got:?}");
            assert_eq!(
                requests_with(&state, "/start"),
                usize::from(starts),
                "{case}"
            );
            assert_eq!(got.is_err(), !missing.is_empty(), "{case}");
            assert_eq!(engine.settling.pending(SIA), got.is_err(), "{case}");
            if let Err(why) = got {
                assert!(why.to_string().contains(missing), "{case}");
            }
        }
    }

    /// An older note says that the old container ran, but Docker never started it.
    #[tokio::test]
    async fn an_old_container_that_never_ran_is_not_started() {
        let (engine, state, _handle, dir) = update_mock().await;
        std::fs::write(dir.path().join(SIA), b"").unwrap();
        set_aside(&state, "running");
        {
            let mut g = state.lock().unwrap();
            g.containers.remove(SIA);
            let old = g.containers.get_mut(&format!("{SIA}-replaced")).unwrap();
            old["Status"] = json!("created");
            old["StartedAt"] = json!("0001-01-01T00:00:00Z");
        }
        recover(&engine, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "created");
    }

    /// The check of an update fails, and the new container cannot be removed. It may still run,
    /// so the update does not count as undone.
    #[tokio::test]
    async fn an_update_is_not_undone_while_the_new_container_may_run() {
        let (engine, state, _handle, _dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.exits_image = Some("sha256:new".to_owned());
            g.refuse_delete_once = Some("cid-0001".to_owned());
        }
        let err = deploy_gated(&engine, &update_spec(), open_gate())
            .await
            .unwrap_err();
        assert!(!is_image_update_undone(&err), "{err}");
        assert!(err.to_string().contains("could not remove"), "{err}");
        assert!(engine.settling.pending(SIA));
    }

    /// Docker leaves out the labels of a container, so nobody knows whose it is.
    #[test]
    fn a_container_without_labels_in_the_answer_is_not_described() {
        let answer =
            |config: Value| json!({"Id": "old-1", "Name": "/x", "State": {}, "Config": config});
        let read = |v: Value| serde_json::from_value::<api::ApiInspectResponse>(v).is_ok();
        assert!(read(answer(json!({"Labels": {}}))));
        assert!(!read(answer(json!({}))));
        assert!(!read(json!({"Id": "old-1", "Name": "/x", "State": {}})));
    }

    /// What somebody else does, and what that is called.
    /// These containers and no others: ID, name, status, and the attempt that made it.
    fn there(state: &Arc<Mutex<MockDaemonState>>, all: &[(&str, &str, &str, &str)]) {
        let made = |(id, name, status, attempt): &(&str, &str, &str, &str)| {
            let mut c = desktop_container(id, name, "sha256:new", status);
            c["Labels"][LABEL_ATTEMPT] = json!(attempt);
            ((*name).to_owned(), c)
        };
        state.lock().unwrap().containers = all.iter().map(made).collect();
    }

    const ASIDE: &str = "cashpilot-sia-hostd-replaced";
    const NEW: &str = "attempt-1";
    const OLD: &str = "attempt-0";

    /// The note of the deploy that made [`NEW`] in place of `old-1`, made by [`OLD`].
    fn noted(engine: &DockerEngine, done: bool) {
        let mut note = open_deploy(true);
        note.old_attempt = OLD.into();
        note.done = done;
        engine.settling.write(SIA, &note).unwrap();
    }

    /// Somebody makes the container `id` again from itself: the same labels, another ID.
    fn made_again(g: &mut MockDaemonState, id: &str, again: &str, status: &str) {
        let (_, c) = g
            .containers
            .iter_mut()
            .find(|(_, c)| c["Id"] == id)
            .unwrap();
        c["Id"] = json!(again);
        c["Status"] = json!(status);
        c["StartedAt"] = json!("made again");
    }

    fn running(state: &Arc<Mutex<MockDaemonState>>) -> Vec<String> {
        let g = state.lock().unwrap();
        let up = g.containers.iter().filter(|(_, c)| is_up(c));
        up.map(|(name, _)| name.clone()).collect()
    }

    /// The old one is made again under a new ID right before its removal. "Not found" is no proof
    /// that it is gone: the note stays, and the next pass removes the other one.
    #[tokio::test]
    async fn an_old_container_that_is_made_again_during_its_removal_goes_too() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", ASIDE, "exited", OLD),
            ],
        );
        noted(&engine, true);
        state.lock().unwrap().once = Some((
            "DELETE /v1.45/containers/old-1".into(),
            Box::new(|g| made_again(g, "old-1", "old-2", "running")),
        ));
        recover(&engine, open_gate()).await.unwrap_err();
        assert!(engine.settling.pending(SIA));
        recover(&engine, open_gate()).await.unwrap();
        assert_eq!(
            ids(&state),
            BTreeMap::from([(SIA.to_owned(), "new-1".to_owned())])
        );
        assert!(!engine.settling.pending(SIA));
        assert!(state.lock().unwrap().volumes_deleted.is_empty());
    }

    /// Docker lists a container without its ID, or one that is gone when it is looked at. Nothing is
    /// known then, and nothing is changed.
    #[tokio::test]
    async fn a_list_that_does_not_hold_changes_nothing() {
        for case in ["no ID", "gone"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let old = ("old-1", ASIDE, "exited", OLD);
            there(&state, &[("new-1", SIA, "running", NEW), old]);
            noted(&engine, true);
            {
                let mut g = state.lock().unwrap();
                if case == "gone" {
                    g.once = Some((
                        "/containers/old-1/json".into(),
                        Box::new(|g| made_again(g, "old-1", "old-2", "running")),
                    ));
                } else {
                    let nameless = desktop_container("", "beside", "sha256:x", "running");
                    g.containers.insert("beside".into(), nameless);
                }
            }
            recover(&engine, open_gate()).await.unwrap_err();
            assert_eq!(requests_with(&state, "DELETE"), 0, "{case}");
            assert_eq!(requests_with(&state, "POST"), 0, "{case}");
            assert!(engine.settling.pending(SIA), "{case}");
            state.lock().unwrap().containers.remove("beside");
            recover(&engine, open_gate()).await.unwrap();
            assert_eq!(running(&state), [SIA], "{case}");
            assert_eq!(ids(&state).len(), 1, "{case}");
        }
    }

    /// The same for one that somebody renamed: it is made again between the list and the look, so
    /// it is not gone, and the user still hears that it runs.
    #[tokio::test]
    async fn an_old_container_that_changes_during_the_look_is_not_gone() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", "my-backup", "running", OLD),
            ],
        );
        noted(&engine, true);
        state.lock().unwrap().once = Some((
            "/containers/old-1/json".into(),
            Box::new(|g| made_again(g, "old-1", "old-2", "running")),
        ));
        for says in ["did not say", "still runs beside"] {
            let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
            assert!(err.contains(says), "{err}");
            assert!(engine.settling.pending(SIA));
        }
    }

    /// The old container comes from a version that gave it no label for its deploy. Made again, it
    /// is known by the set-aside name and by the service.
    #[tokio::test]
    async fn an_old_container_without_its_deploy_is_known_by_its_name() {
        for done in [true, false] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", SIA, "running", NEW),
                    ("old-2", ASIDE, "running", ""),
                ],
            );
            let mut note = open_deploy(true);
            note.done = done;
            engine.settling.write(SIA, &note).unwrap();
            recover(&engine, open_gate()).await.unwrap();
            let left = if done { "new-1" } else { "old-2" };
            assert_eq!(
                ids(&state),
                BTreeMap::from([(SIA.to_owned(), left.to_owned())])
            );
        }
    }

    /// An old container that was made again and has another name is somebody's choice. An undo
    /// that cannot go back to it changes nothing.
    #[tokio::test]
    async fn an_undo_changes_nothing_when_somebody_took_the_old_one() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-2", "my-backup", "exited", OLD),
            ],
        );
        noted(&engine, false);
        let before = held_state(&state);
        let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
        assert!(err.contains("is called my-backup now"), "{err}");
        assert_eq!(held_state(&state), before);
        assert!(engine.settling.pending(SIA));
    }

    /// While the old one is stopped, which can take minutes, somebody removes the new one, or
    /// starts the old one again after the last look. The last copy stays, and what runs is not
    /// killed.
    #[tokio::test]
    async fn a_finish_looks_again_and_kills_nothing() {
        type Late = fn(&mut MockDaemonState);
        let gone: Late = |g| drop(g.containers.remove(SIA));
        let up: Late = |g| g.containers.get_mut(ASIDE).unwrap()["Status"] = json!("running");
        for (at, late) in [("/old-1/stop", gone), ("DELETE ", up)] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let old = ("old-1", ASIDE, "running", OLD);
            there(&state, &[("new-1", SIA, "running", NEW), old]);
            noted(&engine, true);
            state.lock().unwrap().once = Some((at.into(), Box::new(late)));
            recover(&engine, open_gate()).await.unwrap_err();
            assert_eq!(ids(&state)[ASIDE], "old-1", "{at}");
            assert!(engine.settling.pending(SIA), "{at}");
        }
    }

    /// A note that names another service is not about this container.
    #[tokio::test]
    async fn a_note_about_another_service_changes_nothing() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", ASIDE, "exited", OLD),
            ],
        );
        let mut note = open_deploy(true);
        note.service = "other".into();
        engine.settling.write(SIA, &note).unwrap();
        let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
        assert!(err.contains("another service"), "{err}");
        assert_eq!(ids(&state).len(), 2);
        assert_eq!(
            requests_with(&state, "POST") + requests_with(&state, "DELETE"),
            0
        );
    }

    /// An empty note of this Docker, with nothing set aside, is over.
    #[tokio::test]
    async fn an_empty_note_with_nothing_set_aside_goes() {
        let (engine, state, _handle, dir) = update_mock().await;
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(SIA), "").unwrap();
        assert!(engine.settling.pending(SIA));
        recover(&engine, open_gate()).await.unwrap();
        assert!(!engine.settling.pending(SIA));
        assert_only_the_old_one(&state, "running");
    }

    /// An undo stops no gated container that runs: it could not start it again.
    #[tokio::test]
    async fn an_undo_does_not_stop_a_gated_container() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(&state, &[("old-1", SIA, "running", OLD)]);
        noted(&engine, false);
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let (gate, cancel) = (open_gate(), CancellationToken::new());
        let done = engine.recover_deploy(&held, "sia-hostd", SIA, gate, true, cancel);
        assert_eq!(done.await.unwrap(), Recovery::Nothing);
        assert_only_the_old_one(&state, "running");
        assert_eq!(requests_with(&state, "/stop"), 0);
    }

    /// Of several new ones, or several that can be the old one, nobody knows which one counts.
    /// Outside an undo nothing is changed, and the user is told.
    #[tokio::test]
    async fn a_finish_changes_nothing_while_more_than_one_can_be_meant() {
        let two_new = [
            ("new-1", SIA, "running", NEW),
            ("new-2", "elsewhere", "running", NEW),
            ("old-1", ASIDE, "exited", OLD),
        ];
        let two_old = [
            ("new-1", SIA, "running", NEW),
            ("old-2", ASIDE, "running", OLD),
            ("old-3", "elsewhere", "running", OLD),
        ];
        for all in [two_new, two_old] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(&state, &all);
            noted(&engine, true);
            let before = held_state(&state);
            let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
            assert!(err.to_lowercase().contains("more than one"), "{err}");
            assert_eq!(held_state(&state), before);
            assert_eq!(requests_with(&state, "POST"), 0);
            assert!(engine.settling.pending(SIA));
        }
    }

    /// The same after the user stopped the service: that it is down is no news then.
    #[tokio::test]
    async fn a_stopped_old_one_that_was_made_again_stays_stopped() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-2", ASIDE, "exited", OLD),
            ],
        );
        let mut note = open_deploy(false);
        note.old_attempt = OLD.into();
        engine.settling.write(SIA, &note).unwrap();
        let (said, down) = recover(&engine, open_gate()).await.unwrap();
        assert!(said.contains("is stopped, as it was") && !down, "{said}");
        assert_eq!(
            ids(&state),
            BTreeMap::from([(SIA.to_owned(), "old-2".to_owned())])
        );
    }

    /// Docker restarted during a deploy, and an updater made the old container again beside the
    /// new one. The undo takes that one for the old one, and it stays as it is.
    #[tokio::test]
    async fn an_undo_gives_the_name_to_the_old_one_that_was_made_again() {
        for (status, name, says) in [
            ("running", ASIDE, "previous container runs"),
            ("exited", ASIDE, "is stopped. Start it yourself"),
            ("exited", SIA, "is stopped. Start it yourself"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            let new = if name == SIA { "elsewhere" } else { SIA };
            there(
                &state,
                &[("new-1", new, "running", NEW), ("old-2", name, status, OLD)],
            );
            noted(&engine, false);
            let (said, down) = recover(&engine, open_gate()).await.unwrap();
            assert!(said.contains(says), "{said}");
            assert_eq!(down, status == "exited");
            let want = (SIA.to_owned(), status.to_owned(), String::new());
            assert_eq!(held_state(&state), [want]);
            assert_eq!(ids(&state)[SIA], "old-2");
            assert_eq!(
                requests_with(&state, "/start") + requests_with(&state, "/stop"),
                0
            );
            assert!(!engine.settling.pending(SIA));
        }
    }

    /// After a deploy that succeeded somebody took the old container and gave it another name. It
    /// is never stopped or removed. While it runs, the user is told each time what that means.
    #[tokio::test]
    async fn a_finish_leaves_an_old_container_that_somebody_renamed() {
        for id in ["old-1", "old-2"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", SIA, "running", NEW),
                    (id, "my-backup", "running", OLD),
                ],
            );
            noted(&engine, true);
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            for _ in 0..2 {
                let (gate, cancel) = (open_gate(), CancellationToken::new());
                let done = engine.recover_deploy(&held, "sia-hostd", SIA, gate, false, cancel);
                let Recovery::Stays { why, each_time } = done.await.unwrap() else {
                    panic!("{id}");
                };
                assert!(each_time && why.contains("my-backup, which"), "{why}");
                assert!(why.contains("same account and data"), "{why}");
            }
            let c = |g: &mut MockDaemonState| {
                g.containers.get_mut("my-backup").unwrap()["Status"] = json!("exited");
            };
            c(&mut state.lock().unwrap());
            let (said, _) = recover(&engine, open_gate()).await.unwrap();
            assert!(
                said.contains("my-backup") && said.contains("is stopped"),
                "{said}"
            );
            assert!(!engine.settling.pending(SIA));
            assert_eq!(ids(&state).len(), 2);
            assert_eq!(
                requests_with(&state, "POST") + requests_with(&state, "DELETE"),
                0
            );
        }
    }

    /// The container goes between the look and the stop. What has its name then is stopped too when
    /// it is this service, once. Without one, or with a container of somebody else, the stop is
    /// done.
    #[tokio::test]
    async fn a_stop_looks_again_when_the_container_went_meanwhile() {
        for (case, ok, stops) in [
            ("nothing", true, 1),
            ("made again", true, 2),
            ("gone again", true, 2),
            ("not ours", true, 1),
            ("no look", false, 1),
        ] {
            let (engine, state, _, _dir) = direct_mock("running").await;
            let change: Change = Box::new(move |g| {
                g.containers.clear();
                let mut next = desktop_container("new-9", SIA, "sha256:x", "running");
                match case {
                    "nothing" => return,
                    "not ours" => next["Labels"] = json!({}),
                    "no look" => g.refuse_once = Some(format!("/{SIA}/json")),
                    "gone again" => {
                        let gone: Change = Box::new(|g| g.containers.clear());
                        g.once = Some(("/new-9/stop".into(), gone));
                    }
                    _ => {}
                }
                g.containers.insert(SIA.to_owned(), next);
            });
            state.lock().unwrap().once = Some(("/old-1/stop".into(), change));
            let done = by_hand(&engine, "stop", 1, open_gate()).await;
            assert_eq!(done.is_ok(), ok, "{case}: {done:?}");
            assert_eq!(requests_with(&state, "/stop"), stops, "{case}");
            let up = ["not ours", "no look"].contains(&case);
            assert_eq!(running(&state).len(), usize::from(up), "{case}");
        }
    }

    /// The names that this app gives, and the one that Docker Compose uses for a moment, are not
    /// somebody's choice. Nothing is finished then, a deploy does not go over it, and only a
    /// removal ends it. That leaves the container alone and takes the rest.
    #[tokio::test]
    async fn a_name_of_this_app_is_no_other_name() {
        let id = "0123456789abcdef";
        let compose = format!("0123456789ab_{SIA}");
        let copies = [
            format!("{SIA}-2"),
            format!("{SIA}-2-replaced"),
            compose,
            format!("0123456789ab_{ASIDE}"),
        ];
        let each =
            ["running", "exited"].map(|status| copies.iter().map(move |name| (name, status)));
        for (name, status) in each.into_iter().flatten() {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[("new-1", SIA, "running", NEW), (id, name, status, OLD)],
            );
            let mut note = open_deploy(true);
            (note.old, note.old_attempt, note.done) = (id.into(), OLD.into(), true);
            engine.settling.write(SIA, &note).unwrap();
            for deploy in [false, true] {
                let err = if deploy {
                    let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
                    done.map(drop).unwrap_err()
                } else {
                    recover(&engine, open_gate()).await.map(drop).unwrap_err()
                };
                let says = format!("Remove {name} in Docker yourself");
                assert!(err.to_string().contains(&says), "{err}");
                assert_eq!(ids(&state).len(), 2, "{name}");
                assert!(engine.settling.pending(SIA), "{name}");
            }
            engine.take_warnings();
            remove_by_user(&engine).await.unwrap();
            assert!(!engine.settling.pending(SIA), "{name}");
            assert!(!ids(&state).contains_key(SIA), "{name}");
            // One that is kept is named.
            let said = engine.take_warnings().concat();
            let kept = ids(&state).contains_key(name);
            assert_eq!(said.contains(name.as_str()), kept, "{name}: {said}");
            let runs = said.contains("It may still run");
            assert_eq!(runs, kept && status == "running", "{name}: {said}");
        }
    }

    /// The old one runs on under another name. A deploy replaces the new one, by its name, and
    /// tells the user that the other one stays. When the new one has another name too, it changes
    /// nothing and names both.
    #[tokio::test]
    async fn a_deploy_goes_over_a_renamed_old_one_only_with_the_new_one_in_its_place() {
        for name in [SIA, "elsewhere"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", name, "running", NEW),
                    ("old-1", "my-backup", "running", OLD),
                ],
            );
            noted(&engine, true);
            let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let have = ids(&state);
            assert_eq!(have["my-backup"], "old-1");
            if name == SIA {
                done.unwrap();
                assert_eq!((have.len(), &*have[SIA]), (2, "cid-0001"));
                let said = engine.take_warnings();
                assert!(said.iter().any(|w| w.contains("my-backup")), "{said:?}");
            } else {
                let err = done.unwrap_err().to_string();
                assert!(
                    err.contains("my-backup") && err.contains("elsewhere"),
                    "{err}"
                );
                assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
                assert!(engine.settling.pending(SIA));
            }
        }
    }

    /// The old one is gone, and nobody knows whether the new one works. A deploy replaces it only
    /// when it is the only one and has the service's name. Otherwise it names all of them.
    #[tokio::test]
    async fn a_deploy_over_an_open_one_never_leaves_a_second_copy() {
        for (all, goes) in [
            (&[("new-1", SIA, "running", NEW)][..], true),
            (&[("new-1", "elsewhere", "running", NEW)], false),
            (
                &[
                    ("new-1", SIA, "running", NEW),
                    ("new-2", "elsewhere", "running", NEW),
                ],
                false,
            ),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(&state, all);
            noted(&engine, false);
            let done = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            assert_eq!(done.is_ok(), goes, "{done:?}");
            assert_eq!(engine.settling.pending(SIA), !goes);
            assert_eq!(running(&state).len(), all.len());
            if let Err(e) = done {
                assert!(all.iter().all(|c| e.to_string().contains(c.1)), "{e}");
                assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
            }
        }
    }

    /// The new container of a deploy that succeeded is gone. The last copy is not touched by
    /// itself. A deploy takes it back under its name, stopped, and replaces it.
    #[tokio::test]
    async fn a_deploy_replaces_the_last_copy_that_a_finish_keeps() {
        for id in ["old-1", "old-2"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(&state, &[(id, ASIDE, "running", OLD)]);
            noted(&engine, true);
            let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
            assert!(err.contains("Deploy again, or choose Remove"), "{err}");
            assert_eq!(requests_with(&state, "POST"), 0);
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap();
            assert_eq!(
                ids(&state),
                BTreeMap::from([(SIA.to_owned(), "cid-0001".to_owned())])
            );
            assert_eq!(state.lock().unwrap().most_running, 1);
            assert!(!engine.settling.pending(SIA));
        }
    }

    /// Something that nobody can prove to be ours has the set-aside name. It is never touched, the
    /// deploy is not finished, and no deploy goes over it, also when nothing has the name.
    #[tokio::test]
    async fn what_is_not_proven_under_the_set_aside_name_stays() {
        for done in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", SIA, "running", NEW),
                    ("other-1", ASIDE, "running", ""),
                ],
            );
            state.lock().unwrap().containers.get_mut(ASIDE).unwrap()["Labels"] = json!({});
            noted(&engine, done);
            recover(&engine, open_gate()).await.unwrap_err();
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert_eq!(ids(&state).len(), 2);
            assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
            assert!(engine.settling.pending(SIA));
            // Only a removal ends it, and it says what stays.
            remove_by_user(&engine).await.unwrap();
            let said = engine.take_warnings();
            assert!(said.len() == 1 && said[0].contains(ASIDE), "{said:?}");
            assert_eq!(
                ids(&state),
                BTreeMap::from([(ASIDE.to_owned(), "other-1".to_owned())])
            );
            assert!(!engine.settling.pending(SIA));
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let err = err.unwrap_err().to_string();
            assert!(err.contains("another container has the name"), "{err}");
            assert!(!state.lock().unwrap().touched_other);
        }
    }

    /// The same after a note that cannot be read.
    #[tokio::test]
    async fn a_removal_says_what_it_leaves_under_the_set_aside_name() {
        let (engine, state, _handle, dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("other-1", ASIDE, "running", ""),
            ],
        );
        state.lock().unwrap().containers.get_mut(ASIDE).unwrap()["Labels"] = json!({});
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(SIA), "half a rec").unwrap();
        remove_by_user(&engine).await.unwrap();
        let said = engine.take_warnings().join("\n");
        assert!(said.contains(&format!("{ASIDE} is still there")), "{said}");
        assert!(!engine.settling.pending(SIA));
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap_err();
        assert_eq!(running(&state), [ASIDE]);
    }

    /// A deploy that fails before it has a note put the wallet into the file. That goes back only
    /// while the old container is down, and the user is told when it stays.
    #[tokio::test]
    async fn a_wallet_without_a_note_goes_back_only_under_a_container_that_is_down() {
        for status in ["running", "exited"] {
            let (engine, state, _handle, dir) = update_mock().await;
            state.lock().unwrap().containers.get_mut(SIA).unwrap()["Status"] = json!(status);
            // The folder for the note cannot be made.
            let folder = dir.path().join(endpoint_key(&engine));
            state.lock().unwrap().once = Some((
                "PUT ".into(),
                Box::new(move |_| std::fs::write(folder, "").unwrap()),
            ));
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let err = deploy_gated(&engine, &spec, open_gate()).await.unwrap_err();
            let up = status == "running";
            assert!(err.to_string().contains("could not be saved"), "{err}");
            assert_eq!(err.to_string().contains("stays in"), up, "{err}");
            assert_eq!(wallet_file(&state.lock().unwrap()), up);
            assert_only_the_old_one_of(&state, status);
        }
    }

    /// [`assert_only_the_old_one`], where helper containers for the wallet came and went.
    fn assert_only_the_old_one_of(state: &Arc<Mutex<MockDaemonState>>, status: &str) {
        let want = (SIA.to_owned(), status.to_owned(), String::new());
        assert_eq!(held_state(state), [want]);
        assert_eq!(ids(state)[SIA], "old-1");
    }

    /// The stop of the old container is lost on its way, so it can still come. The undo stops it
    /// once more before the wallet goes back and before its start. A stop that Docker refused does
    /// not come, so the old one just runs on.
    #[tokio::test]
    async fn an_undo_stops_again_what_a_lost_stop_can_still_reach() {
        for lost in [true, false] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                let (line, once) = ("/old-1/stop".to_owned(), &mut *g);
                if lost {
                    once.lose_once = Some(line);
                } else {
                    once.refuse_once = Some(line);
                }
            }
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let err = deploy_gated(&engine, &spec, open_gate()).await.unwrap_err();
            assert_only_the_old_one_of(&state, "running");
            let g = state.lock().unwrap();
            let sent = |what: &str| g.requests.iter().filter(|r| r.contains(what)).count();
            assert_eq!(sent("/old-1/stop"), 1 + usize::from(lost));
            assert_eq!(sent("/old-1/start"), usize::from(lost));
            assert_eq!(wallet_file(&g), !lost, "{err}");
            assert_eq!(err.to_string().contains("stays in"), !lost, "{err}");
            assert!(!g.wallet_under_a_copy);
            drop(g);
            assert!(!engine.settling.pending(SIA));
        }
    }

    /// The old container starts again by itself during the stop, and that start is the one that
    /// an undo goes by. It cannot be noted: nothing is renamed, and the old one runs again.
    #[tokio::test]
    async fn a_newer_start_is_noted_before_the_rename() {
        for noted in [true, false] {
            let (engine, state, _handle, dir) = update_mock().await;
            let file = dir
                .path()
                .join(endpoint_key(&engine))
                .join(format!("{SIA}+new"));
            {
                let mut g = state.lock().unwrap();
                g.create_error = Some("no space".into());
                g.once = Some((
                    "/old-1/stop".into(),
                    Box::new(move |g| {
                        g.containers.get_mut(SIA).unwrap()["StartedAt"] = json!("by itself");
                        if !noted {
                            std::fs::create_dir(file).unwrap();
                        }
                    }),
                ));
            }
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert_only_the_old_one(&state, "running");
            assert_eq!(requests_with(&state, "/rename"), if noted { 2 } else { 0 });
            assert!(!engine.settling.pending(SIA));
        }
    }

    /// A first deploy. Once its container was started, or while Docker can still make it, the
    /// wallet stays in the file, and the user is told so.
    #[tokio::test]
    async fn the_wallet_of_a_first_deploy_stays_after_a_start() {
        for (case, stays) in [
            ("refused create", false),
            ("lost create", true),
            ("started", true),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.containers.clear();
                match case {
                    "refused create" => g.fail_create_named = Some(SIA.into()),
                    "lost create" => {
                        g.once = Some((
                            "PUT ".into(),
                            Box::new(|g| g.lose_once = Some("/containers/create".into())),
                        ));
                    }
                    _ => g.start_error = Some("port in use".into()),
                }
            }
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let err = deploy_gated(&engine, &spec, open_gate()).await.unwrap_err();
            assert!(ids(&state).is_empty(), "{case}");
            assert_eq!(wallet_file(&state.lock().unwrap()), stays, "{case}: {err}");
            assert_eq!(err.to_string().contains("stays in"), stays, "{case}: {err}");
            // The note stays silently for a create that can still come.
            assert_eq!(engine.settling.pending(SIA), case == "lost create");
        }
    }

    /// The create of a first deploy has no answer and makes its container later. Until then a pass
    /// says nothing, and then it goes. A start by the user never starts it, and no deploy waits.
    #[tokio::test]
    async fn a_late_first_container_goes_and_is_never_started() {
        for then in ["pass", "start", "restart", "deploy"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(&state, &[]);
            state.lock().unwrap().lose_once = Some("/containers/create".into());
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            for _ in 0..2 {
                assert_eq!(recover(&engine, open_gate()).await.unwrap().0, "");
                assert!(engine.settling.pending(SIA));
            }
            let Unfinished::Open(note) = engine.settling.unfinished(SIA) else {
                panic!("the note is not there");
            };
            there(&state, &[("late-1", SIA, "created", &note.attempt)]);
            match then {
                "pass" => {
                    let (said, _) = recover(&engine, open_gate()).await.unwrap();
                    assert!(said.contains("first deploy"), "{said}");
                }
                "deploy" => drop(
                    deploy_gated(&engine, &direct_spec(1), open_gate())
                        .await
                        .unwrap(),
                ),
                _ => {
                    let err = by_hand(&engine, then, 1, open_gate()).await.unwrap_err();
                    assert!(
                        err.to_string().contains("Deploy cashpilot-sia-hostd again"),
                        "{err}"
                    );
                }
            }
            assert_eq!(requests_with(&state, "/late-1/start"), 0, "{then}");
            assert_eq!(requests_with(&state, "/late-1/restart"), 0, "{then}");
            assert_eq!(ids(&state).values().filter(|id| *id == "late-1").count(), 0);
            assert_eq!(ids(&state).len(), usize::from(then == "deploy"));
            assert!(!engine.settling.pending(SIA), "{then}");
        }
    }

    /// The fence's guard, as far as it starts containers: a gated one that is down, is not noted
    /// as stopped, and may be started.
    #[derive(Default)]
    struct Guard(Mutex<BTreeSet<String>>);

    impl Guard {
        fn mark(&self, name: &str, stopped: bool) -> Result<bool, String> {
            let mut st = self.0.lock().unwrap();
            Ok(if stopped {
                st.insert(name.to_owned())
            } else {
                st.remove(name)
            })
        }

        fn starts(&self, engine: &DockerEngine, state: &Arc<Mutex<MockDaemonState>>) -> usize {
            let may: Vec<String> = may_start(engine, state)
                .into_iter()
                .filter(|(name, up)| !up && !self.0.lock().unwrap().contains(name))
                .map(|(name, _)| name)
                .collect();
            let mut g = state.lock().unwrap();
            for name in &may {
                g.containers.get_mut(name).unwrap()["Status"] = json!("running");
            }
            may.len()
        }
    }

    /// The containers that anybody may start now, and whether they run: the guard of the LAN
    /// fence, the retry of a failed start, the move to a new network and the health check all ask
    /// this.
    fn may_start(
        engine: &DockerEngine,
        state: &Arc<Mutex<MockDaemonState>>,
    ) -> Vec<(String, bool)> {
        let g = state.lock().unwrap();
        let labels = |c: &Value| -> BTreeMap<String, String> {
            serde_json::from_value(c["Labels"].clone()).unwrap_or_default()
        };
        let all: Vec<_> = (g.containers.iter())
            .map(|(name, c)| (c["Id"].as_str().unwrap(), format!("/{name}"), labels(c)))
            .collect();
        let listed = || all.iter().map(|(id, name, l)| (*id, name.as_str(), l));
        let may = |c: &Value| {
            cashpilot_desktop_app::unsettled(
                c["Id"].as_str().unwrap(),
                listed(),
                &engine.settling,
                cashpilot_desktop_app::StartedBy::App,
            )
            .is_none()
        };
        (g.containers.iter())
            .filter(|(_, c)| api::is_desktop_container(&labels(c)) && may(c))
            .map(|(name, c)| (name.clone(), is_up(c)))
            .collect()
    }

    /// A gated service. Its deploy is cut off during the create, the user removes or stops it, and
    /// the create lands after that. The guard does not start what the user does not want, and the
    /// next deploy by the user makes it run again.
    #[tokio::test]
    async fn the_guard_does_not_start_what_the_user_removed_or_stopped() {
        for (act, by_label, remade) in [
            ("remove", false, false),
            ("remove", true, false),
            ("stop", false, false),
            ("stop", true, false),
            // Somebody made the old one again meanwhile, so the note has not its ID.
            ("remove", true, true),
            ("stop", true, true),
        ] {
            let case = format!("{act}, by its label {by_label}, made again {remade}");
            let guard = Guard::default();
            let (engine, state, direct, _dir) = direct_mock("running").await;
            let fence = filter(Some(NET));
            let on = json!({ FENCE_NETWORK: { "NetworkID": NET } });
            {
                let mut g = state.lock().unwrap();
                attach_old(&mut g, on.clone());
                if by_label {
                    g.containers.get_mut(SIA).unwrap()["Labels"][LABEL_FENCE_GATED] = json!("true");
                }
                g.lose_once = Some("/containers/create".into());
                // The app is not there any more to undo it.
                g.once = Some((
                    "/containers/create".into(),
                    Box::new(|g| g.refuse_connections = true),
                ));
            }
            let mut spec = gated_spec();
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), String::new());
            deploy_gated(&engine, &spec, on_filtered(&direct, &fence))
                .await
                .unwrap_err();
            state.lock().unwrap().refuse_connections = false;
            assert!(ids(&state).contains_key(ASIDE), "{case}: {:?}", ids(&state));
            let Unfinished::Open(open) = engine.settling.unfinished(SIA) else {
                panic!("{case}: the note is not there");
            };

            let old = if remade { "old-9" } else { "old-1" };
            state.lock().unwrap().containers.get_mut(ASIDE).unwrap()["Id"] = json!(old);
            let mark_stopped = |name: &str, stopped: bool| guard.mark(name, stopped);
            let note = StopNote {
                gated: !by_label,
                mark_stopped: &mark_stopped,
                container: None,
            };
            let locker = SlugLocker::new();
            {
                let (held, _g) = locker.try_lock("sia-hostd").unwrap();
                let cancel = CancellationToken::new();
                if act == "stop" {
                    let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
                    assert!(matches!(done, Err(ContainerError::NotFound(_))), "{done:?}");
                } else {
                    let plan = engine.plan_removal("sia-hostd", None, cancel.clone());
                    let plan = plan.await.unwrap();
                    let session = engine.open_session(cancel.clone()).await.unwrap();
                    let wish = session.not_wanted(&held, "sia-hostd", 1, note, cancel.clone());
                    wish.await.unwrap();
                    let opts = RemoveOptions::default();
                    session.remove(&held, &plan, 1, opts, cancel).await.unwrap();
                    assert!(ids(&state).is_empty() && !engine.settling.pending(SIA));
                }
            }
            if act == "remove" {
                there(&state, &[("late-1", SIA, "created", &open.attempt)]);
            } else {
                recover(&engine, open_gate()).await.unwrap();
                assert_eq!(ids(&state)[SIA], old, "{case}");
            }
            assert_eq!(guard.starts(&engine, &state), 0, "{case}");
            assert!(running(&state).is_empty(), "{case}");
            // What the service layer does after a deploy by the user.
            deploy_gated(&engine, &gated_spec(), on_filtered(&direct, &fence))
                .await
                .unwrap();
            guard.mark(SIA, false).unwrap();
            assert_eq!(running(&state), [SIA], "{case}");
        }
    }

    /// A removal takes what the last deploy made, under any name, and the old one only under a
    /// name of this app. No volume goes that the user was not shown.
    #[tokio::test]
    async fn a_removal_takes_every_new_one_and_leaves_what_somebody_took() {
        for done in [false, true] {
            for old in [ASIDE, "my-archive"] {
                let (engine, state, _handle, _dir) = update_mock().await;
                there(
                    &state,
                    &[
                        ("new-1", "elsewhere", "running", NEW),
                        ("new-2", "copy-of-it", "running", NEW),
                        ("old-1", old, "exited", OLD),
                    ],
                );
                noted(&engine, done);
                remove_by_user(&engine).await.unwrap();
                let left: Vec<String> = ids(&state).into_keys().collect();
                let want: &[&str] = if old == ASIDE { &[] } else { &[old] };
                assert_eq!(left, want, "done {done}");
                assert!(!engine.settling.pending(SIA));
                assert!(state.lock().unwrap().volumes_deleted.is_empty());
            }
        }
    }

    /// The old container was made by hand and has no labels. Only the note says that it belongs to
    /// the service, and a removal takes it too.
    #[tokio::test]
    async fn a_removal_takes_an_old_container_that_only_the_note_knows() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", ASIDE, "exited", ""),
            ],
        );
        state.lock().unwrap().containers.get_mut(ASIDE).unwrap()["Labels"] = json!({});
        noted(&engine, false);
        remove_by_user(&engine).await.unwrap();
        assert!(ids(&state).is_empty());
        assert_eq!(engine.take_warnings(), Vec::<String>::new());
        assert!(!engine.settling.pending(SIA));
    }

    /// Somebody removes the container after the user confirmed. What the last deploy made under
    /// another name goes all the same, and then the note. While it cannot go, this is a failure
    /// and not "gone", so the service stays on the dashboard.
    #[tokio::test]
    async fn a_container_that_vanished_leaves_nothing_of_its_note() {
        for stays in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("main-1", SIA, "running", ""),
                    ("new-1", "elsewhere", "running", NEW),
                ],
            );
            noted(&engine, false);
            let cancel = CancellationToken::new();
            let plan = engine.plan_removal("sia-hostd", None, cancel.clone());
            let plan = plan.await.unwrap();
            assert_eq!(plan.container_id, "main-1");
            {
                let mut g = state.lock().unwrap();
                g.containers.remove(SIA);
                g.refuse_delete_once = stays.then(|| "new-1".to_owned());
            }
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let opts = RemoveOptions::default();
            let done = engine.remove(&held, &plan, 1, opts, cancel).await;
            let e = done.unwrap_err();
            assert_eq!(matches!(e, ContainerError::NotFound(_)), !stays, "{e}");
            assert_eq!(ids(&state).is_empty(), !stays);
            assert_eq!(engine.settling.pending(SIA), stays);
        }
    }

    /// The user stops a service whose last deploy is not finished yet. The old one runs again:
    /// it goes too, and when it cannot be stopped, the stop is no success.
    #[tokio::test]
    async fn a_stop_ends_the_old_one_as_well() {
        for (new, refused) in [(SIA, false), ("elsewhere", false), (SIA, true)] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", new, "running", NEW),
                    ("old-1", ASIDE, "running", OLD),
                ],
            );
            noted(&engine, true);
            if refused {
                state.lock().unwrap().refuse_once = Some("/old-1/stop".into());
            }
            let done = by_hand(&engine, "stop", 1, open_gate()).await;
            let up = running(&state);
            if refused {
                let err = done.unwrap_err().to_string();
                assert!(
                    err.contains("may still run") && err.contains(ASIDE),
                    "{err}"
                );
                assert_eq!(up, [ASIDE]);
                by_hand(&engine, "stop", 1, open_gate()).await.unwrap();
            } else {
                assert_eq!(done.is_ok(), new == SIA, "{done:?}");
            }
            assert!(!ids(&state).contains_key(ASIDE));
            assert!(!running(&state).contains(&ASIDE.to_owned()));
            assert!(!engine.settling.pending(SIA));
        }
    }

    /// The old one is down and only cannot be removed: the stop is a success with a warning.
    #[tokio::test]
    async fn a_stop_is_a_success_while_only_a_removal_is_left() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", ASIDE, "exited", OLD),
            ],
        );
        noted(&engine, true);
        state.lock().unwrap().refuse_delete_once = Some("old-1".into());
        by_hand(&engine, "stop", 1, open_gate()).await.unwrap();
        assert!(running(&state).is_empty());
        let said = engine.take_warnings();
        assert!(
            said.len() == 1 && said[0].contains("could not be removed"),
            "{said:?}"
        );
        assert!(engine.settling.pending(SIA));
        // Docker does not start it by itself in the meantime.
        let policy = state.lock().unwrap().containers[ASIDE]["HostConfig"]["RestartPolicy"].clone();
        assert_eq!(policy["Name"], json!("no"));
    }

    /// The user starts a service whose last deploy is not finished: that comes first, and while it
    /// cannot be finished, nothing is started beside the old one.
    #[tokio::test]
    async fn a_start_finishes_the_last_deploy_first() {
        for what in ["start", "restart"] {
            for refused in [false, true] {
                let (engine, state, _handle, _dir) = update_mock().await;
                there(
                    &state,
                    &[
                        ("new-1", SIA, "exited", NEW),
                        ("old-1", ASIDE, "running", OLD),
                    ],
                );
                noted(&engine, true);
                if refused {
                    state.lock().unwrap().refuse_once = Some("/old-1/stop".into());
                }
                let done = by_hand(&engine, what, 1, open_gate()).await;
                assert_eq!(done.is_err(), refused, "{done:?}");
                assert_eq!(running(&state), [if refused { ASIDE } else { SIA }]);
                assert_eq!(engine.settling.pending(SIA), refused);
                assert_eq!(state.lock().unwrap().most_running, 1);
            }
        }
    }

    /// The start of the old one failed in an undo, so it is down although it ran. The next deploy
    /// remembers that: when it fails as well, the old one runs again.
    #[tokio::test]
    async fn a_deploy_takes_over_that_the_old_one_has_to_run() {
        let (engine, state, _handle, dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "running", NEW),
                ("old-1", ASIDE, "exited", OLD),
            ],
        );
        std::fs::write(dir.path().join(SIA), "").unwrap();
        let mut note = open_deploy(true);
        note.shared = true;
        engine.settling.write(SIA, &note).unwrap();
        state.lock().unwrap().start_error = Some("port in use".into());
        let (_, down) = recover(&engine, open_gate()).await.unwrap();
        assert!(down && engine.settling.pending(SIA));
        assert!(dir.path().join(SIA).exists(), "it goes with the note");
        {
            let mut g = state.lock().unwrap();
            g.create_error = Some("no space".into());
            // The pass before the deploy fails like the one above.
            g.once = Some((
                "/containers/create".into(),
                Box::new(|g| g.start_error = None),
            ));
        }
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap_err();
        assert_only_the_old_one(&state, "running");
        assert!(!engine.settling.pending(SIA));
        assert!(!dir.path().join(SIA).exists(), "the shared note went first");
    }

    /// A note from the shared folder that was taken over goes together with it, wherever the pass
    /// before was cut, and also at a removal.
    #[tokio::test]
    async fn a_shared_note_never_outlives_its_deploy() {
        for (status, name, shared_left, remove) in [
            ("exited", ASIDE, true, false),
            ("exited", SIA, true, false),
            ("running", SIA, true, false),
            ("running", SIA, false, false),
            ("exited", ASIDE, true, true),
            ("running", SIA, true, true),
        ] {
            let (engine, state, _handle, dir) = update_mock().await;
            there(&state, &[("old-1", name, status, OLD)]);
            let file = dir.path().join(SIA);
            if shared_left {
                std::fs::write(&file, "").unwrap();
            }
            let mut note = open_deploy(true);
            (note.attempt, note.shared) = (String::new(), true);
            engine.settling.write(SIA, &note).unwrap();
            if remove {
                remove_by_user(&engine).await.unwrap();
                assert!(ids(&state).is_empty());
            } else {
                recover(&engine, open_gate()).await.unwrap();
                assert_only_the_old_one(&state, "running");
            }
            assert!(
                !file.exists() && !engine.settling.pending(SIA),
                "{status} {name}"
            );
        }
    }

    /// The shared note cannot be removed: the own one stays too, and the next pass ends both.
    #[tokio::test]
    async fn the_shared_note_goes_first() {
        let (engine, state, _handle, dir) = update_mock().await;
        there(&state, &[("old-1", ASIDE, "exited", OLD)]);
        let file = dir.path().join(SIA);
        std::fs::create_dir(&file).unwrap();
        let mut note = open_deploy(true);
        (note.attempt, note.shared) = (String::new(), true);
        engine.settling.write(SIA, &note).unwrap();
        recover(&engine, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "running");
        assert!(engine.settling.pending(SIA));
        std::fs::remove_dir(&file).unwrap();
        recover(&engine, open_gate()).await.unwrap();
        assert!(!engine.settling.pending(SIA));
    }

    /// What a start by the user leaves when the last deploy did not finish: the version before it
    /// runs, whatever was up, and what that deploy made is never started and is gone.
    #[tokio::test]
    async fn a_start_after_an_unfinished_deploy_runs_the_version_before_it() {
        for what in ["start", "restart"] {
            for (new, old, ran) in [
                ("exited", "exited", true),
                ("exited", "running", true),
                ("created", "exited", true),
                ("running", "exited", true),
                // It did not run before, or the user stopped it since.
                ("exited", "exited", false),
            ] {
                let case = format!("{what}, new {new}, old {old}, ran {ran}");
                let (engine, state, _handle, _dir) = update_mock().await;
                there(
                    &state,
                    &[("new-1", SIA, new, NEW), ("old-1", ASIDE, old, OLD)],
                );
                engine.settling.write(SIA, &open_deploy(ran)).unwrap();
                by_hand(&engine, what, 1, open_gate()).await.unwrap();
                assert_only_the_old_one(&state, "running");
                assert_eq!(requests_with(&state, "/new-1/start"), 0, "{case}");
                assert_eq!(requests_with(&state, "/new-1/restart"), 0, "{case}");
                // The undo started it, or the user's start did: never both.
                let once =
                    requests_with(&state, "/old-1/start") + requests_with(&state, "/old-1/restart");
                assert_eq!(once, 1, "{case}: {:?}", state.lock().unwrap().requests);
                assert_eq!(state.lock().unwrap().most_running, 1, "{case}");
                assert!(!engine.settling.pending(SIA), "{case}");
            }
        }
    }

    /// The old one of an undone deploy could not be started, or runs only behind the LAN fence.
    /// The first is an error, and nothing more is tried. The second is left to the start that goes
    /// through the fence, and to its guard, whatever the user stopped before.
    #[tokio::test]
    async fn a_start_says_what_became_of_the_version_before() {
        let (engine, state, _handle, _dir) = update_mock().await;
        set_aside(&state, "exited");
        leave_open(&engine);
        state.lock().unwrap().start_error = Some("port is already allocated".into());
        let err = by_hand(&engine, "start", 1, open_gate()).await.unwrap_err();
        assert!(
            err.to_string().contains("port is already allocated"),
            "{err}"
        );
        assert_eq!(requests_with(&state, "/start"), 1);
        assert!(engine.settling.pending(SIA) && may_start(&engine, &state).is_empty());
        state.lock().unwrap().start_error = None;
        by_hand(&engine, "start", 1, open_gate()).await.unwrap();
        assert_only_the_old_one(&state, "running");

        let (engine, state, _handle, dir) = update_mock().await;
        engine.set_holds_dir(&dir.path().join("holds"));
        set_aside(&state, "exited");
        engine.settling.write(SIA, &open_deploy(false)).unwrap();
        engine.holds.note_untold("old-1");
        let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
        let (gate, cancel) = (open_gate(), CancellationToken::new());
        let back = engine.settle_before_start(&held, "sia-hostd", 1, gate, true, cancel);
        assert_eq!(back.await.unwrap(), Some(Back::Guard));
        assert_eq!(requests_with(&state, "/start"), 0);
        assert_eq!(engine.open_stops().unwrap(), BTreeSet::new());
        assert_eq!(Guard::default().starts(&engine, &state), 1);
        assert_only_the_old_one(&state, "running");
    }

    /// The states that the app cannot settle by itself. Each one names what ends it, and that
    /// works. Until then nothing starts the container that nobody checked, and the data stays.
    #[tokio::test]
    async fn every_state_that_stays_has_a_way_out() {
        let new = |status| ("new-1", SIA, status, NEW);
        let old = |name, status| ("old-1", name, status, OLD);
        for (case, note, all, says, ends) in [
            (
                "its renamed old one runs",
                "done",
                vec![new("exited"), old("kept-by-me", "running")],
                "Stop or remove kept-by-me",
                &["deploy", "remove"][..],
            ),
            (
                "another one has the set-aside name",
                "done",
                vec![new("exited"), ("x-1", ASIDE, "exited", "")],
                "Choose Remove",
                &["remove"],
            ),
            (
                "the new one is gone",
                "done",
                vec![old(ASIDE, "exited")],
                "or choose Remove",
                &["deploy", "remove"],
            ),
            (
                "the new one is gone, and the old one was renamed",
                "done",
                vec![old("kept-by-me", "exited")],
                "Remove kept-by-me in Docker yourself, then deploy",
                &["by hand", "remove"],
            ),
            (
                "no note, the new one was renamed",
                "none",
                vec![
                    ("new-1", "kept-by-me", "running", NEW),
                    old(ASIDE, "exited"),
                ],
                "Rename kept-by-me back to cashpilot-sia-hostd, or remove it",
                &["by hand", "rename"],
            ),
            (
                "the old one is gone",
                "open",
                vec![new("exited")],
                "Deploy it again",
                &["deploy", "remove"],
            ),
            (
                "a first deploy without an answer",
                "first",
                vec![],
                "Deploy cashpilot-sia-hostd again",
                &["deploy", "remove"],
            ),
            (
                "a note that cannot be read",
                "half a rec",
                vec![new("exited"), old(ASIDE, "running")],
                "Choose Remove",
                &["remove"],
            ),
            (
                "an empty note, and no proof",
                "",
                vec![new("exited"), old(ASIDE, "exited")],
                "Choose Remove",
                &["remove"],
            ),
            (
                "no note, and the new one never ran",
                "none",
                vec![new("created"), old(ASIDE, "exited")],
                "Choose Remove",
                &["remove"],
            ),
        ] {
            for by in ends {
                let case = format!("{case}, {by}");
                let (engine, state, _handle, dir) = update_mock().await;
                there(&state, &all);
                if says == "Choose Remove" && note == "done" {
                    let mut g = state.lock().unwrap();
                    g.containers.get_mut(ASIDE).unwrap()["Labels"] = json!({});
                }
                match note {
                    "done" | "open" => noted(&engine, note == "done"),
                    "first" => {
                        let first = OpenDeploy {
                            old: String::new(),
                            old_attempt: String::new(),
                            ..open_deploy(false)
                        };
                        engine.settling.write(SIA, &first).unwrap();
                    }
                    "none" => {}
                    text => {
                        let own = dir.path().join(endpoint_key(&engine));
                        std::fs::create_dir_all(&own).unwrap();
                        std::fs::write(own.join(SIA), text).unwrap();
                    }
                }
                let before = ids(&state);
                for what in ["start", "restart"] {
                    let err = by_hand(&engine, what, 1, open_gate()).await.unwrap_err();
                    assert!(err.to_string().contains(says), "{case}: {what}: {err}");
                    let may = may_start(&engine, &state);
                    assert!(may.is_empty(), "{case}: {what}: {may:?}");
                }
                assert_eq!(ids(&state), before, "{case}");
                assert_eq!(requests_with(&state, "start"), 0, "{case}");
                if *by == "remove" {
                    remove_by_user(&engine).await.unwrap();
                    let left = ids(&state);
                    assert!(!left.values().any(|id| id == "new-1"), "{case}: {left:?}");
                    // What is not proven to be ours is the user's to remove, as it says.
                    let mut g = state.lock().unwrap();
                    g.containers.retain(|_, c| c["Id"] == "old-1");
                }
                // What the user does in Docker, as it says.
                match *by {
                    "by hand" => drop(state.lock().unwrap().containers.remove("kept-by-me")),
                    "rename" => give_name(&mut state.lock().unwrap(), "kept-by-me", SIA),
                    _ => {}
                }
                let spec = direct_spec(1);
                let deployed = deploy_gated(&engine, &spec, open_gate()).await;
                deployed.unwrap_or_else(|e| panic!("{case}: {e}"));
                by_hand(&engine, "stop", 1, open_gate()).await.unwrap();
                by_hand(&engine, "start", 1, open_gate()).await.unwrap();
                let g = state.lock().unwrap();
                assert!(is_up(&g.containers[SIA]), "{case}");
                assert!(g.volumes_deleted.is_empty(), "{case}");
                drop(g);
                assert!(!engine.settling.pending(SIA), "{case}");
            }
        }
    }

    /// The folder of the notes cannot be read. A removal does not help then, so nobody is told to
    /// remove the service, and nothing is started.
    #[tokio::test]
    async fn notes_that_cannot_be_read_at_all_name_their_folder() {
        let (engine, state, _handle, dir) = update_mock().await;
        // A file is in its place.
        std::fs::write(dir.path().join(endpoint_key(&engine)), "").unwrap();
        set_aside(&state, "exited");
        let err = by_hand(&engine, "start", 1, open_gate()).await.unwrap_err();
        let err = err.to_string();
        assert!(err.contains(&endpoint_key(&engine)), "{err}");
        assert!(!err.contains("Remove"), "{err}");
        assert_eq!(requests_with(&state, "/start"), 0);
    }

    /// A shared note that this Docker has no use for blocks nothing and stays.
    #[tokio::test]
    async fn an_unused_shared_note_blocks_nothing() {
        for text in ["", "half a rec"] {
            let (engine, state, _handle, dir) = update_mock().await;
            let file = dir.path().join(SIA);
            std::fs::write(&file, text).unwrap();
            assert!(!engine.settling.pending(SIA));
            for what in ["stop", "start", "restart"] {
                by_hand(&engine, what, 1, open_gate()).await.unwrap();
            }
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap();
            remove_by_user(&engine).await.unwrap();
            assert_eq!(engine.take_warnings(), Vec::<String>::new());
            assert!(ids(&state).is_empty() && file.exists());
        }
    }

    /// A shared note that is not empty, or that cannot be read, is not taken over. With a
    /// set-aside container of ours nothing is changed, and the user is told which file it is. An
    /// own note wins over it.
    #[tokio::test]
    async fn a_shared_note_that_says_nothing_is_not_used() {
        for (folder, own) in [(false, false), (true, false), (false, true)] {
            let (engine, state, _handle, dir) = update_mock().await;
            set_aside(&state, "running");
            let file = dir.path().join(SIA);
            if folder {
                std::fs::create_dir(&file).unwrap();
            } else {
                std::fs::write(&file, "half a rec").unwrap();
            }
            if own {
                leave_open(&engine);
                recover(&engine, open_gate()).await.unwrap();
                assert_only_the_old_one(&state, "running");
                assert!(file.exists());
                continue;
            }
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            let err = err.unwrap_err().to_string();
            assert!(err.contains(&file.display().to_string()), "{err}");
            assert_eq!(ids(&state).len(), 2);
            assert_eq!(requests_with(&state, "POST /v1.45/containers"), 0);
        }
    }

    /// Without its label nothing proves which container a deploy made. The old one comes back only
    /// while no other container of this very copy is there. Another copy, or one that runs through
    /// a proxy, does not count.
    #[tokio::test]
    async fn an_unproven_note_looks_only_at_its_own_copy() {
        for (beside, comes_back) in [("copy 2", true), ("proxied", true), ("the same", false)] {
            let (engine, state, _handle, dir) = update_mock().await;
            there(
                &state,
                &[
                    ("old-1", ASIDE, "exited", OLD),
                    ("new-1", "beside", "running", NEW),
                ],
            );
            {
                let mut g = state.lock().unwrap();
                let labels = &mut g.containers.get_mut("beside").unwrap()["Labels"];
                match beside {
                    "copy 2" => labels[LABEL_INSTANCE] = json!("2"),
                    "proxied" => labels[LABEL_PROXY] = json!("7"),
                    _ => {}
                }
            }
            std::fs::write(dir.path().join(SIA), "").unwrap();
            let done = recover(&engine, open_gate()).await;
            assert_eq!(done.is_ok(), comes_back, "{beside}: {done:?}");
            assert_eq!(ids(&state)["beside"], "new-1", "{beside}");
            let name = if comes_back { SIA } else { ASIDE };
            assert_eq!(ids(&state)[name], "old-1", "{beside}");
            assert_eq!(requests_with(&state, "DELETE"), 0, "{beside}");
        }
    }

    /// The catalog alone says that a service runs only behind the fence, and its container has no
    /// label about it. An undo leaves its start to the guard.
    #[tokio::test]
    async fn an_undo_leaves_a_gated_service_of_the_catalog_to_the_guard() {
        for gated in [false, true] {
            let (engine, state, _handle, _dir) = update_mock().await;
            set_aside(&state, "running");
            leave_open(&engine);
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let (gate, cancel) = (open_gate(), CancellationToken::new());
            let done = engine.recover_deploy(&held, "sia-hostd", SIA, gate, gated, cancel);
            let back = if gated { Back::Guard } else { Back::Started };
            assert_eq!(done.await.unwrap(), Recovery::Undone(back));
            assert_only_the_old_one(&state, if gated { "exited" } else { "running" });
        }
    }

    /// While nobody knows whether the old one may start (the app closes, a setting cannot be
    /// read), its deploy stays open, and the next recovery starts it. A known no ends the deploy.
    #[tokio::test]
    async fn an_undo_that_cannot_ask_for_the_start_leaves_it_to_the_next_one() {
        for (code, ends) in [
            ("setting_unknown", false),
            ("route_unknown", false),
            ("proxied_only", true),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            set_aside(&state, "running");
            leave_open(&engine);
            let direct = FakeDirectStart::default();
            direct.refuse(code);
            let (said, down) = recover(&engine, direct.gate()).await.unwrap();
            assert!(down && said.contains(code), "{code}: {said}");
            assert_only_the_old_one(&state, "exited");
            assert_eq!(engine.settling.pending(SIA), !ends, "{code}");
            direct.allow();
            recover(&engine, direct.gate()).await.unwrap();
            assert_only_the_old_one(&state, if ends { "exited" } else { "running" });
            assert!(!engine.settling.pending(SIA), "{code}");
        }
    }

    /// The old container of a deploy that is done, or one that has the set-aside name, never gets
    /// back a restart policy that a hold took: Docker would start it beside the new one.
    #[tokio::test]
    async fn a_hold_gives_no_policy_back_to_a_replaced_container() {
        for (name, note, back) in [
            (ASIDE, true, false),
            ("cashpilot-sia-hostd-2", true, false),
            (ASIDE, false, false),
            (SIA, false, true),
        ] {
            let (engine, state, _handle, dir) = update_mock().await;
            engine.set_holds_dir(&dir.path().join("holds"));
            there(&state, &[("old-1", name, "exited", OLD)]);
            {
                let mut g = state.lock().unwrap();
                let c = g.containers.get_mut(name).unwrap();
                c["HostConfig"]["RestartPolicy"] = json!({"Name": "unless-stopped"});
            }
            let direct = FakeDirectStart::default();
            direct.refuse("proxied_only");
            settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(held_state(&state)[0].2, "no", "{name}");
            if note {
                noted(&engine, true);
            }
            direct.allow();
            settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            let policy = if back { "unless-stopped" } else { "no" };
            assert_eq!(held_state(&state)[0].2, policy, "{name}, {note}");
        }
    }

    /// A service whose own name ends like that of a set-aside container has its policy back.
    #[tokio::test]
    async fn a_hold_gives_the_policy_back_to_a_service_named_like_a_replaced_one() {
        let (engine, state, _handle, dir) = update_mock().await;
        engine.set_holds_dir(&dir.path().join("holds"));
        let slug = "sia-hostd-replaced";
        there(&state, &[("own-1", ASIDE, "exited", OLD)]);
        {
            let mut g = state.lock().unwrap();
            let c = g.containers.get_mut(ASIDE).unwrap();
            c["Labels"][LABEL_SERVICE] = json!(slug);
            c["HostConfig"]["RestartPolicy"] = json!({"Name": "unless-stopped"});
        }
        let direct = FakeDirectStart::default();
        let hold = async || {
            let mark_stopped = |_: &str, _: bool| Ok(true);
            let hold = DirectHold {
                direct: &direct,
                gated: false,
                stop_timeout_secs: 1,
                mark_stopped: &mark_stopped,
                step: HoldStep::Policy,
            };
            let (held, _g) = SlugLocker::new().try_lock(slug).unwrap();
            let done = engine.settle_direct(&held, slug, hold, CancellationToken::new());
            assert!(done.await.unwrap().left.is_empty());
            held_state(&state)[0].2.clone()
        };
        direct.refuse("proxied_only");
        assert_eq!(hold().await, "no");
        direct.allow();
        assert_eq!(hold().await, "unless-stopped");
    }

    /// While the notes cannot be listed, any container can be a replaced one: no restart policy is
    /// given back. The next pass that can read them does it.
    #[tokio::test]
    async fn a_hold_gives_no_policy_back_while_the_notes_cannot_be_read() {
        let (engine, state, _handle, dir) = update_mock().await;
        engine.set_holds_dir(&dir.path().join("holds"));
        let direct = FakeDirectStart::default();
        direct.refuse("proxied_only");
        let c = |g: &mut MockDaemonState| {
            let c = g.containers.get_mut(SIA).unwrap();
            c["Status"] = json!("exited");
            c["HostConfig"]["RestartPolicy"] = json!({"Name": "unless-stopped"});
        };
        c(&mut state.lock().unwrap());
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        direct.allow();
        let folder = dir.path().join(endpoint_key(&engine));
        std::fs::write(&folder, "").unwrap();
        for policy in ["no", "unless-stopped"] {
            settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(held_state(&state)[0].2, policy);
            let _ = std::fs::remove_file(&folder);
        }
    }

    /// Docker restarts before the old container of a finished deploy is gone, or in the middle of
    /// a deploy, and starts it by its policy. Both run until the next pass, which ends with one.
    #[tokio::test]
    async fn a_docker_restart_beside_the_old_container_ends_at_the_next_pass() {
        for (done, policy_ignored, status) in [
            (true, false, "exited"),
            (true, true, "running"),
            (false, false, "exited"),
        ] {
            let (engine, state, _handle, _dir) = update_mock().await;
            there(
                &state,
                &[
                    ("new-1", SIA, "running", NEW),
                    ("old-1", ASIDE, status, OLD),
                ],
            );
            {
                let mut g = state.lock().unwrap();
                for (c, policy) in [(SIA, "unless-stopped"), (ASIDE, "always")] {
                    let c = g.containers.get_mut(c).unwrap();
                    c["HostConfig"]["RestartPolicy"] = json!({ "Name": policy });
                    c["HasBeenStarted"] = json!(true);
                }
                g.update_ignored_once = policy_ignored;
                if policy_ignored {
                    g.refuse_delete_once = Some("old-1".into());
                }
            }
            noted(&engine, done);
            if policy_ignored {
                recover(&engine, open_gate()).await.unwrap_err();
                assert_eq!(requests_with(&state, "/old-1/update"), 1);
            }
            reboot(&state);
            assert_eq!(running(&state).len(), 2);
            recover(&engine, open_gate()).await.unwrap();
            let id = if done { "new-1" } else { "old-1" };
            assert_eq!(
                ids(&state),
                BTreeMap::from([(SIA.to_owned(), id.to_owned())])
            );
            assert_eq!(running(&state), [SIA]);
            assert!(!engine.settling.pending(SIA));
        }
    }

    type Named = (&'static str, fn(&mut MockDaemonState));

    /// What happens to the request number `at`, and what somebody else does as it arrives.
    #[derive(Clone, Copy)]
    struct Fault {
        at: usize,
        how: Option<How>,
        /// It comes with the last fault.
        change: Option<Named>,
        /// Direct starts are forbidden from then on.
        refused: bool,
        /// How many requests later the next one has a fault, and which.
        then: Option<(usize, How)>,
    }

    impl Fault {
        /// Sets it. Whoever waits for the answer hears that the app ends.
        fn set(
            self,
            state: &Arc<Mutex<MockDaemonState>>,
            direct: &Arc<FakeDirectStart>,
        ) -> Arc<tokio::sync::Notify> {
            let ended = Arc::new(tokio::sync::Notify::new());
            let direct = Arc::clone(direct);
            let change: Change = Box::new(move |g| {
                if let Some((_, change)) = self.change {
                    change(g);
                }
                if self.refused {
                    direct.refuse("proxied_only");
                    g.no_start_from = Some(g.requests.len());
                }
            });
            let mut g = state.lock().unwrap();
            let (first, second): (Change, Change) = if self.then.is_some() {
                (Box::new(|_| {}), change)
            } else {
                (change, Box::new(|_| {}))
            };
            g.fault = Some((self.at, first, self.how, Arc::clone(&ended)));
            g.second = self.then.map(|(at, how)| (at, how, second));
            ended
        }

        fn quiet(self) -> bool {
            self.change.is_none() && !self.refused
        }

        /// The notes are on the disk where the app ends. For all cases that takes minutes.
        fn keep_notes(self, engine: &DockerEngine) -> Option<tempfile::TempDir> {
            let ends = matches!(self.how, Some(How::Ends)) && self.then.is_none();
            (self.quiet() && ends).then(|| {
                let dir = tempfile::tempdir().unwrap();
                engine.set_settling_dir(dir.path().to_owned());
                dir
            })
        }
    }

    impl std::fmt::Display for Fault {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let who = self.change.map_or("nobody else", |c| c.0);
            let (at, how, refused, then) = (self.at, self.how, self.refused, self.then);
            write!(
                f,
                "request {at} {how:?}, {who}, refused {refused}, then {then:?}"
            )
        }
    }

    const APP_ENDED: &str = "the app ended";

    /// What `act` says, or that the app ended before it could.
    async fn until_it_ends<T>(
        act: impl Future<Output = Result<T, ContainerError>>,
        ended: &tokio::sync::Notify,
    ) -> Result<(), String> {
        tokio::select! {
            done = act => done.map(drop).map_err(|e| e.to_string()),
            () = ended.notified() => Err(APP_ENDED.to_owned()),
        }
    }

    /// How many copies there are, and how many of them run.
    fn count(g: &MockDaemonState) -> (usize, usize) {
        let up = copies(g).filter(|c| is_up(c)).count();
        (copies(g).count(), up)
    }

    /// What must never happen, whatever the fault is.
    fn broken(g: &MockDaemonState) -> Option<&'static str> {
        let late = g.no_start_from.unwrap_or(g.requests.len());
        let started = g.requests[late..].iter().any(|r| r.ends_with("/start"));
        [
            (g.most_running > 1, "two copies ran at once"),
            (g.touched_other, "it acted on a container that is not ours"),
            (g.by_name, "it changed a container by its name"),
            (started, "a start after direct starts were forbidden"),
            (!g.volumes_deleted.is_empty(), "it deleted data"),
            (g.wallet_under_a_copy, "the wallet changed under a copy"),
        ]
        .into_iter()
        .find(|b| b.0)
        .map(|b| b.1)
    }

    /// What there is before the step with the fault.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Before {
        /// The old container runs.
        Runs,
        /// The same, but it was made by hand, without our labels.
        ByHand,
        /// The old one is down.
        Down,
        /// Nothing.
        Fresh,
        /// A deploy did not finish, and both of its containers are there.
        Open,
    }

    /// The step with the fault.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Step {
        Deploy,
        /// With a check time.
        Checked,
        /// It brings a wallet for the service, which has none.
        Wallet,
        Recovery,
        /// A deploy, after which the user stops the service and the app starts again.
        ThenStop,
    }

    const STARTED_BY_SOMEBODY: Named = ("somebody starts the old one", |g| {
        // Later than its stop, or beside another one, nobody can keep two of them apart.
        let late = g.requests.iter().any(|r| r.ends_with("/stop"))
            || g.containers
                .values()
                .any(|c| c["Id"] != "old-1" && is_up(c));
        let old = g.containers.values_mut().find(|c| c["Id"] == "old-1");
        if let Some(old) = old.filter(|_| !late) {
            old["Status"] = json!("running");
            old["StartedAt"] = json!("by somebody");
        }
    });

    const MOVED_AND_STARTED: Named = ("somebody starts the new one under another name", |g| {
        let new = |c: &Value| c["Id"].as_str().is_some_and(|id| id.starts_with("cid-"));
        if g.containers.get(SIA).is_some_and(new) && copies(g).all(|c| new(c) || !is_up(c)) {
            give_name(g, SIA, "elsewhere");
            g.containers.get_mut("elsewhere").unwrap()["Status"] = json!("running");
        }
    });

    fn wallet_file(g: &MockDaemonState) -> bool {
        let file = g.files.get("/data/hostd.yml");
        file.is_some_and(|f| String::from_utf8_lossy(f).contains(&phrase()))
    }

    /// One step with a fault, and deploys after it until all is well. `Ok(false)`: the fault is
    /// at a request that this step does not make.
    async fn a_step_with_a_fault(before: Before, step: Step, fault: Fault) -> Result<bool, String> {
        let Fault {
            at, how, change, ..
        } = fault;
        let (engine, state, _handle) = start_mock_daemon().await;
        let _dir = fault.keep_notes(&engine);
        // A check of 1 s looks when it begins and when it ends. A slow answer ends neither look,
        // so the requests of a deploy are the same ones each time.
        let engine = engine.with_settle_timing(SettleTiming {
            poll: std::time::Duration::from_secs(1),
            grace: std::time::Duration::from_secs(3600),
            look_timeout: std::time::Duration::from_secs(3600),
        });
        if before == Before::Open {
            set_aside(&state, "running");
            leave_open(&engine);
        } else if before != Before::Fresh {
            let status = if before == Before::Down {
                "exited"
            } else {
                "running"
            };
            let mut old = desktop_container("old-1", SIA, "sha256:old", status);
            if before == Before::ByHand {
                old["Labels"] = json!({});
            }
            let mut g = state.lock().unwrap();
            g.containers.insert(SIA.to_owned(), old);
        }
        state.lock().unwrap().image_id = Some("sha256:new".to_owned());
        let direct = Arc::new(FakeDirectStart::default());
        let ended = fault.set(&state, &direct);
        let case = format!("{before:?}, {step:?}, {fault}");
        let wrong = |when: &str, what: &str| {
            let requests = &state.lock().unwrap().requests;
            Err(format!("{case}: {when}: {what}\n    {requests:?}"))
        };
        let mut spec = direct_spec(1);
        spec.settle_seconds = u32::from(step == Step::Checked);
        if step == Step::Wallet {
            spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
        }
        let mut done = if step == Step::Recovery {
            until_it_ends(recover(&engine, direct.gate()), &ended).await
        } else {
            until_it_ends(deploy_gated(&engine, &spec, direct.gate()), &ended).await
        };
        if state.lock().unwrap().fault.is_some() && fault.then.is_none() {
            return Ok(false);
        }
        // The old container goes when the deploy is over. What somebody else does from then on is
        // not about it, and an old one that is not ours is left to the user.
        let over = (state.lock().unwrap().requests.iter())
            .position(|r| r.starts_with("DELETE") && r.ends_with("/old-1"));
        let left =
            before == Before::ByHand && matches!(how, Some(How::Refused)) && over == Some(at);
        let later = fault.then.is_some();
        if left || change.is_some() && over.is_some_and(|over| later || over <= at) {
            return Ok(true);
        }
        // Between the last list and the removal of the old one, nobody can see that the new one is
        // gone.
        let last_list = over.and_then(|over| {
            let requests = &state.lock().unwrap().requests;
            requests[..over]
                .iter()
                .rposition(|r| r.ends_with("/containers/json"))
        });
        if change.is_some_and(|c| c.0 == "the holder is removed")
            && last_list.is_some_and(|last| last < at)
        {
            return Ok(true);
        }
        // Nobody can see a change between the last look at the old one and the removal of the new
        // one, nor, when there was no container, tell a deploy from what had the name before it.
        let looked = |end: &str| {
            (state.lock().unwrap().requests.iter().take(at))
                .any(|r| r.starts_with("GET") && r.ends_with(end))
        };
        let gone = change.is_some_and(|c| c.0 == "the old one is removed");
        if gone && before == Before::Open && looked("/old-1/json")
            || change.is_some() && before == Before::Fresh && !looked(&format!("/{SIA}/json"))
        {
            return Ok(true);
        }
        if step == Step::ThenStop {
            // Not found: there was nothing to stop, and the user is told that.
            if by_hand(&engine, "stop", 1, open_gate()).await.is_ok() {
                let recovered = recover(&engine, direct.gate()).await;
                if count(&state.lock().unwrap()).1 > 0 {
                    return wrong("the stop", &format!("a copy runs: {recovered:?}"));
                }
            }
            return Ok(true);
        }
        let (mut settled, mut left_over, mut succeeded) = (false, false, false);
        for when in ["the step", "a deploy", "the 2nd deploy", "the 3rd deploy"] {
            // What gets another name once a deploy succeeded, by its answer or by its note, is no
            // copy that the app knows.
            let moved = state.lock().unwrap().containers.contains_key("elsewhere");
            if moved && succeeded {
                break;
            }
            let first = when == "the step";
            let ((copies, running), name, new_up, broken, wallet) = {
                let g = state.lock().unwrap();
                let last = g.deleted_last.then_some("the last copy was removed");
                let last = last.filter(|_| before != Before::Fresh);
                let name = g.containers.get(SIA).map(|c| c["Id"].clone());
                let new_up = g
                    .containers
                    .values()
                    .any(|c| is_up(c) && c["Id"].as_str().unwrap().starts_with("cid-"));
                (
                    count(&g),
                    name,
                    new_up,
                    broken(&g).or(last),
                    wallet_file(&g),
                )
            };
            let pending = engine.settling.pending(SIA);
            if let Some(what) = broken {
                return wrong(when, what);
            }
            // A deploy that is done and could not remove the old one said so. Its labels tell the
            // next one what it is.
            if copies > 1 && done.is_err() && !pending && !left_over {
                return wrong(when, "two copies, and no record of it");
            }
            let made = name.as_ref().is_some_and(|id| id != "old-1");
            let alone = first && copies == 1 && made && before != Before::Fresh;
            if alone && done.is_err() && change.is_some() && !pending {
                // Nobody knows whether it works, and the one to go back to is gone.
                return wrong(when, "only the new one is left, and no record of it");
            }
            if step == Step::Wallet && first {
                let told = done
                    .as_ref()
                    .is_err_and(|e| e.contains("stays in") || e == APP_ENDED);
                if new_up && !wallet {
                    return wrong(when, "the new one runs without its wallet");
                }
                if done.is_err() && !new_up && !pending && wallet && !told {
                    return wrong(
                        when,
                        "the wallet of a failed deploy stays, and nobody says so",
                    );
                }
            }
            if fault.quiet() && settled && (done.is_err() || running != 1 || copies != 1) {
                return wrong(when, &format!("{done:?}, {copies} copies, {running} run"));
            }
            let deployed = !first || step != Step::Recovery;
            if deployed && done.is_ok() && name == Some(json!("old-1")) {
                return wrong(when, "done, but the old container is there");
            }
            let noted = matches!(engine.settling.unfinished(SIA), Unfinished::Done(_));
            succeeded = done.is_ok() || noted;
            // A first deploy has nothing to go back to.
            if moved && succeeded || change.is_some() && before == Before::Fresh {
                break;
            }
            settled = state.lock().unwrap().fault.is_none();
            let spec = direct_spec(1);
            let since = state.lock().unwrap().requests.len();
            let was_left = copies > 1 && (done.is_ok() || left_over);
            done = until_it_ends(deploy_gated(&engine, &spec, direct.gate()), &ended).await;
            left_over = was_left
                && !(state.lock().unwrap().requests[since..].iter())
                    .any(|r| r.contains("/rename") || r.contains("/create?"));
        }
        Ok(true)
    }

    fn give_name(g: &mut MockDaemonState, from: &str, to: &str) {
        if let Some(mut c) = g.containers.remove(from) {
            c["Name"] = json!(format!("/{to}"));
            g.containers.insert(to.to_owned(), c);
        }
    }

    const CHANGES: [Named; 5] = [
        ("another container of the service takes the name", |g| {
            let other = desktop_container("other-1", SIA, "sha256:x", "created");
            g.containers.entry(SIA.to_owned()).or_insert(other);
        }),
        ("a container that is not ours takes the name", |g| {
            let mut other = desktop_container("other-1", SIA, "sha256:x", "created");
            other["Labels"] = json!({});
            g.containers.entry(SIA.to_owned()).or_insert(other);
        }),
        ("the holder gets another name", |g| {
            if g.containers.get(SIA).is_some_and(|c| c["Id"] != "old-1") {
                give_name(g, SIA, "elsewhere");
            }
        }),
        ("the holder is removed", |g| {
            if g.containers.len() > 1 {
                g.containers.remove(SIA);
            }
        }),
        ("the old one is removed", |g| {
            g.containers.remove(&format!("{SIA}-replaced"));
        }),
    ];

    const HOWS: [Option<How>; 5] = [
        None,
        Some(How::Refused),
        Some(How::Lost),
        Some(How::Unheard),
        Some(How::Ends),
    ];

    /// Runs all of them. How many faults were met.
    async fn all_right(
        cases: impl IntoIterator<Item = BoxFuture<'static, Result<bool, String>>>,
    ) -> usize {
        // Not all at once: a request has only so much time.
        let mut cases = cases.into_iter();
        let mut run: tokio::task::JoinSet<_> = cases.by_ref().take(32).collect();
        let (mut met, mut wrong) = (0, Vec::new());
        while let Some(case) = run.join_next().await {
            match case.unwrap() {
                Ok(hit) => met += usize::from(hit),
                Err(why) => wrong.push(why),
            }
            if let Some(next) = cases.next() {
                run.spawn(next);
            }
        }
        wrong.sort();
        let all = wrong.join("\n");
        assert!(wrong.is_empty(), "{} wrong:\n{all}", wrong.len());
        met
    }

    /// Each request of a deploy, a recovery and a deploy with a wallet fails, loses its answer or
    /// is the last one before the app ends, and at each of them somebody else renames, removes,
    /// makes or starts a container, or direct starts are forbidden. Whatever happens, a container
    /// that is not ours is not touched, two copies never run at once, the last one stays, what is
    /// not finished is on record, the user's stop counts, and the wallet file is the one of the
    /// copy that runs. The next deploy puts it right when nobody else was there.
    ///
    /// `requests`: the first ones ask what the engine is and pull the image, a recovery only the
    /// former.
    async fn survives(steps: &[(Before, Step, std::ops::Range<usize>)], at_least: usize) {
        let mut cases: Vec<BoxFuture<'static, _>> = Vec::new();
        for (before, step, requests) in steps.iter().cloned() {
            for (at, how) in requests.flat_map(|at| HOWS.map(|how| (at, how))) {
                let mut add = |change, refused| {
                    let then = None;
                    let fault = Fault {
                        at,
                        how,
                        change,
                        refused,
                        then,
                    };
                    cases.push(Box::pin(a_step_with_a_fault(before, step, fault)));
                };
                add(None, false);
                if step == Step::ThenStop {
                    continue;
                }
                add(None, true);
                for change in CHANGES.into_iter().chain([STARTED_BY_SOMEBODY]) {
                    add(Some(change), false);
                }
            }
        }
        let met = all_right(cases).await;
        assert!(met > at_least, "{met} faults were met");
    }

    #[tokio::test]
    async fn a_deploy_survives_a_fault_at_each_of_its_requests() {
        let steps = [(Before::Runs, Step::Deploy, 7..26)];
        survives(&steps, 600).await;
    }

    #[tokio::test]
    async fn a_deploy_over_a_container_that_is_down_survives_a_fault() {
        let steps = [(Before::Down, Step::Deploy, 7..26)];
        survives(&steps, 600).await;
    }

    #[tokio::test]
    async fn a_deploy_over_a_container_made_by_hand_survives_a_fault() {
        let steps = [(Before::ByHand, Step::Deploy, 7..26)];
        survives(&steps, 600).await;
    }

    #[tokio::test]
    async fn a_deploy_with_a_check_time_survives_a_fault() {
        let steps = [(Before::Runs, Step::Checked, 7..30)];
        survives(&steps, 700).await;
    }

    #[tokio::test]
    async fn a_deploy_with_a_wallet_survives_a_fault() {
        let steps = [(Before::Runs, Step::Wallet, 7..34)];
        survives(&steps, 800).await;
    }

    #[tokio::test]
    async fn a_first_deploy_survives_a_fault() {
        let steps = [
            (Before::Fresh, Step::Deploy, 7..22),
            (Before::Fresh, Step::Wallet, 7..26),
        ];
        survives(&steps, 700).await;
    }

    #[tokio::test]
    async fn a_deploy_over_an_open_one_survives_a_fault() {
        let steps = [(Before::Open, Step::Deploy, 7..40)];
        survives(&steps, 800).await;
    }

    #[tokio::test]
    async fn a_recovery_and_a_stop_survive_a_fault() {
        let steps = [
            (Before::Open, Step::Recovery, 3..18),
            (Before::Runs, Step::ThenStop, 7..26),
        ];
        survives(&steps, 350).await;
    }

    /// The same with one more fault, in what the app does because of the first one: the undo, the
    /// recovery after an end, or the next deploy. Somebody else can have started the new container
    /// under another name by then.
    async fn survives_two(
        step: Step,
        requests: std::ops::Range<usize>,
        change: Option<Named>,
        at_least: usize,
    ) {
        let mut cases: Vec<BoxFuture<'static, _>> = Vec::new();
        for (at, how) in requests.flat_map(|at| HOWS.map(|how| (at, how))) {
            for then in (0..9).flat_map(|at| HOWS.map(|how| Some((at, how?)))) {
                if how.is_none() || then.is_none() {
                    continue;
                }
                let refused = false;
                let fault = Fault {
                    at,
                    how,
                    change,
                    refused,
                    then,
                };
                cases.push(Box::pin(a_step_with_a_fault(Before::Runs, step, fault)));
            }
        }
        let met = all_right(cases).await;
        assert!(met > at_least, "{met} faults were met");
    }

    #[tokio::test]
    async fn a_deploy_survives_a_second_fault() {
        survives_two(Step::Deploy, 9..18, None, 1200).await;
    }

    #[tokio::test]
    async fn a_deploy_survives_a_second_fault_and_a_moved_container() {
        survives_two(Step::Deploy, 9..18, Some(MOVED_AND_STARTED), 1200).await;
    }

    #[tokio::test]
    async fn a_deploy_with_a_wallet_survives_a_second_fault() {
        survives_two(Step::Wallet, 16..26, None, 1300).await;
    }

    /// The user removes the service and keeps its data. `open`: its last deploy did not finish.
    async fn removal_with_a_fault(open: bool, fault: Fault) -> Result<bool, String> {
        let (engine, state, _handle) = start_mock_daemon().await;
        let _dir = fault.keep_notes(&engine);
        if open {
            set_aside(&state, "running");
            leave_open(&engine);
        } else {
            let old = desktop_container("old-1", SIA, "sha256:old", "running");
            let mut g = state.lock().unwrap();
            g.containers.insert(SIA.to_owned(), old);
        }
        let ended = fault.set(&state, &Arc::default());
        let mut done = until_it_ends(remove_by_user(&engine), &ended).await;
        if state.lock().unwrap().fault.is_some() {
            return Ok(false);
        }
        for when in ["the removal", "the next removal"] {
            // What has another name is no copy that the app knows.
            let renamed = fault.change.is_some_and(|c| c.0.contains("another name"));
            let what = {
                let g = state.lock().unwrap();
                let started = g.requests.iter().any(|r| r.ends_with("/start"));
                broken(&g)
                    .or(started.then_some("a removal started a container"))
                    .or((done.is_ok() && !renamed && count(&g).0 > 0).then_some("a copy is left"))
            };
            let failed = when == "the next removal" && fault.quiet() && done.is_err();
            if let Some(what) = what.or(failed.then_some("it failed again")) {
                let requests = &state.lock().unwrap().requests;
                return Err(format!(
                    "open {open}, {fault}: {when}: {what}: {done:?}\n    {requests:?}"
                ));
            }
            done = remove_by_user(&engine).await.map_err(|e| e.to_string());
        }
        // What was open is over with the last copy.
        if fault.quiet() {
            let recovered = recover(&engine, open_gate()).await;
            let up = count(&state.lock().unwrap()).1;
            if recovered.is_err() || up > 0 || engine.settling.pending(SIA) {
                return Err(format!(
                    "open {open}, {fault}: the recovery: {recovered:?}, {up} run"
                ));
            }
        }
        Ok(true)
    }

    /// The same faults and changes at each request of a removal by the user. It starts nothing
    /// and keeps the data, a container that is not ours stays, and it says that it is done only
    /// when no copy is left. When nobody else was there, the next removal finishes it.
    #[tokio::test]
    async fn a_removal_survives_a_fault_at_each_of_its_requests() {
        let mut cases: Vec<BoxFuture<'static, _>> = Vec::new();
        for open in [false, true] {
            for (at, how) in (0..40).flat_map(|at| HOWS.map(|how| (at, how))) {
                // The first change makes one more container that the user wants removed.
                let changes = CHANGES[1..].iter().copied().map(Some);
                for change in std::iter::once(None).chain(changes) {
                    let refused = false;
                    let then = None;
                    let fault = Fault {
                        at,
                        how,
                        change,
                        refused,
                        then,
                    };
                    cases.push(Box::pin(removal_with_a_fault(open, fault)));
                }
            }
        }
        let met = all_right(cases).await;
        assert!(met > 700, "{met} faults were met");
    }

    /// What the note says when the app is there again.
    const NOTES: [&str; 5] = ["as it was", "half a rec", "", "without an endpoint", "gone"];

    /// Docker restarts, with every container that ran once.
    fn docker_restarts(state: &Arc<Mutex<MockDaemonState>>) {
        for c in state.lock().unwrap().containers.values_mut() {
            c["HostConfig"]["RestartPolicy"] = json!({ "Name": "unless-stopped" });
            c["HasBeenStarted"] = json!(c["Status"] != "created");
        }
        reboot(state);
    }

    /// Everything that the app starts by itself: what may be started is started, unless the user
    /// stopped it, and what runs is restarted.
    fn starts_by_itself(engine: &DockerEngine, state: &Arc<Mutex<MockDaemonState>>, stops: &Guard) {
        for (name, up) in may_start(engine, state) {
            if !up && stops.0.lock().unwrap().contains(&name) {
                continue;
            }
            let mut g = state.lock().unwrap();
            let c = g.containers.get_mut(&name).unwrap();
            c["Status"] = json!("running");
            c["StoppedByHand"] = json!(false);
            let line = format!("POST /containers/{}/start", c["Id"].as_str().unwrap());
            g.requests.push(line.clone());
            watch(&mut g, &line, 1);
        }
    }

    /// Who gets another name after the cut, and which: the previous container (`true`) or the new
    /// one, as Docker Compose or a user names it.
    type Renamed = Option<(bool, &'static str)>;

    /// A deploy is cut at a request, its note is `note` then, `renamed` happens, Docker restarts or
    /// not, and `next` comes. After that come the recovery, the starts of the app and another restart of Docker.
    /// `Ok(false)`: there is no such request or no note.
    async fn next_after_a_cut(
        (before, gated): (Before, bool),
        (at, how): (usize, How),
        (note, renamed): (&'static str, Renamed),
        restarted: bool,
        next: &'static str,
    ) -> Result<bool, String> {
        let (engine, state, _handle) = start_mock_daemon().await;
        let engine = engine.with_settle_timing(fast_timing());
        let dir = tempfile::tempdir().unwrap();
        let (direct, fence) = (Arc::new(FakeDirectStart::default()), filter(Some(NET)));
        let gate = || match gated {
            true => on_filtered(&direct, &fence),
            false => direct.gate(),
        };
        if before != Before::Fresh {
            let old = desktop_container("old-1", SIA, "sha256:old", "running");
            let mut g = state.lock().unwrap();
            g.containers.insert(SIA.to_owned(), old);
            if gated {
                attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
            }
        }
        state.lock().unwrap().image_id = Some("sha256:new".to_owned());
        let fault = Fault {
            at,
            how: Some(how),
            change: None,
            refused: false,
            then: None,
        };
        let ended = fault.set(&state, &direct);
        let spec = if gated { gated_spec() } else { direct_spec(1) };
        let done = until_it_ends(deploy_gated(&engine, &spec, gate()), &ended).await;
        let left = engine.settling.unfinished(SIA);
        if state.lock().unwrap().fault.is_some() || left == Unfinished::No && note != "as it was" {
            return Ok(false);
        }
        let checked = done.is_ok() || matches!(left, Unfinished::Done(_));
        match note {
            "as it was" => {}
            "gone" => engine.settling.over(SIA, true).unwrap(),
            text => {
                let own = dir.path().join(endpoint_key(&engine));
                std::fs::create_dir(&own).unwrap();
                let (folder, text) = match text {
                    "without an endpoint" => (dir.path(), ""),
                    text => (own.as_path(), text),
                };
                std::fs::write(folder.join(SIA), text).unwrap();
                engine.set_settling_dir(dir.path().to_owned());
            }
        }
        if let Some((old, to)) = renamed {
            let mut g = state.lock().unwrap();
            let found = g.containers.iter().find(|(name, c)| {
                (c["Id"] == "old-1") == old && [SIA, ASIDE].contains(&name.as_str())
            });
            let Some(from) = found.map(|(name, _)| name.clone()) else {
                return Ok(false);
            };
            give_name(&mut g, &from, to);
        }
        let since = state.lock().unwrap().requests.len();
        let never_ran: Vec<String> = (state.lock().unwrap().containers.values())
            .filter(|c| c["Status"] == "created")
            .map(|c| c["Id"].as_str().unwrap().to_owned())
            .collect();
        if restarted {
            docker_restarts(&state);
        }
        let stops = Guard::default();
        let mark_stopped = |name: &str, stopped: bool| stops.mark(name, stopped);
        let by_user = StopNote {
            gated,
            mark_stopped: &mark_stopped,
            container: None,
        };
        let acted = match next {
            "stop" => {
                let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
                let cancel = CancellationToken::new();
                engine.stop(&held, "sia-hostd", 1, 1, by_user, cancel).await
            }
            "remove" => remove_noting(&engine, by_user).await,
            "nothing" => Ok(()),
            start => {
                let done = by_hand(&engine, start, 1, gate()).await;
                if done.is_ok() {
                    stops.mark(SIA, false).unwrap();
                }
                done
            }
        };
        for then in [
            "at once", "starts", "recovery", "starts", "Docker", "starts", "recovery",
        ] {
            match then {
                "starts" => starts_by_itself(&engine, &state, &stops),
                "recovery" => drop(recover(&engine, gate()).await),
                "Docker" => docker_restarts(&state),
                _ => {}
            }
            let g = state.lock().unwrap();
            let started = |id: &str| {
                g.requests[since..].iter().any(|r| {
                    r.ends_with(&format!("/{id}/start")) || r.ends_with(&format!("/{id}/restart"))
                })
            };
            // Without a note only one that never ran shows that nobody checked it. A first deploy
            // has no old container beside it, so there nothing shows it: a deploy that only
            // creates leaves the same.
            let old_renamed = renamed.is_some_and(|(old, _)| old);
            let unchecked = match note {
                // The same when the old one beside it has another name.
                "gone" if old_renamed => false,
                "gone" | "" | "without an endpoint" if before == Before::Fresh => false,
                "gone" => !checked && never_ran.iter().any(|id| started(id)),
                _ => {
                    !checked
                        && (g.next_id > 0)
                        && (1..=g.next_id).any(|n| started(&format!("cid-{n:04}")))
                }
            };
            // A removal does not know one with another name when there is no note, and leaves the
            // previous one, which it names.
            let unknown = note == "gone" || left == Unfinished::No || old_renamed;
            let renamed_to = renamed.map(|(_, to)| to);
            let up = (g.containers.iter())
                .filter(|(name, c)| is_up(c) && !(unknown && renamed_to == Some(name.as_str())))
                .count();
            let starts = ["start", "restart"].contains(&next);
            let ends = ["stop", "remove"].contains(&next);
            let what = [
                (g.started_beside, "a second copy was started"),
                (unchecked, "a container that nobody checked was started"),
                (
                    ends && acted.is_ok() && up > 0,
                    "it runs after the user ended it",
                ),
                (
                    starts && acted.is_ok() && up != 1,
                    "it was started, and not one copy runs",
                ),
                (!g.volumes_deleted.is_empty(), "it deleted data"),
            ]
            .into_iter()
            .find(|w| w.0);
            if let Some((_, what)) = what {
                return Err(format!(
                    "{before:?}, gated {gated}, request {at} {how:?}, note {note:?}, renamed {renamed:?}, restarted {restarted}, {next}: {then}: {what}: {acted:?}\n    {:?}\n    {:?}",
                    ids_of(&g),
                    &g.requests[since..]
                ));
            }
        }
        Ok(true)
    }

    fn ids_of(g: &MockDaemonState) -> Vec<String> {
        let one = |(name, c): (&String, &Value)| format!("{name} {} {}", c["Id"], c["Status"]);
        g.containers.iter().map(one).collect()
    }

    /// Who gets another name after a cut at the request `at`. The two names take turns, and only
    /// the end of the app leaves everything as the cut found it: each case takes local ports, and
    /// there are not that many.
    fn renames(at: usize, how: How, note: &str) -> Vec<Renamed> {
        let to = ["kept-by-me", "0123456789ab_cashpilot-sia-hostd-replaced"][at % 2];
        // A note that says nothing is the same as none for a rename.
        match matches!(how, How::Ends) && ["as it was", "gone"].contains(&note) {
            true => vec![None, Some((true, to)), Some((false, to))],
            false => vec![None],
        }
    }

    /// All of them for one `next`. Whatever it is: the app never starts a second copy, it never
    /// starts what nobody checked, and nothing runs after the user stopped or removed it.
    async fn comes_next(next: &'static str, at_least: usize) {
        let mut cases: Vec<BoxFuture<'static, _>> = Vec::new();
        for (kind, requests) in [
            ((Before::Runs, false), 9..26),
            ((Before::Runs, true), 9..28),
            ((Before::Fresh, false), 9..18),
        ] {
            for at in requests {
                for how in [How::Refused, How::Unheard, How::Ends] {
                    for note in NOTES {
                        let all = renames(at, how, note).into_iter();
                        for (renamed, restarted) in all.flat_map(|r| [(r, false), (r, true)]) {
                            let (cut, after) = ((at, how), (note, renamed));
                            let case = next_after_a_cut(kind, cut, after, restarted, next);
                            cases.push(Box::pin(case));
                        }
                    }
                }
            }
        }
        let met = all_right(cases).await;
        assert!(met > at_least, "{met} cuts were met");
    }

    #[tokio::test]
    async fn a_start_survives_every_cut_before_it() {
        comes_next("start", 300).await;
    }

    #[tokio::test]
    async fn a_restart_survives_every_cut_before_it() {
        comes_next("restart", 300).await;
    }

    #[tokio::test]
    async fn a_stop_survives_every_cut_before_it() {
        comes_next("stop", 300).await;
    }

    #[tokio::test]
    async fn a_removal_survives_every_cut_before_it() {
        comes_next("remove", 300).await;
    }

    #[tokio::test]
    async fn the_starts_of_the_app_survive_every_cut_before_them() {
        comes_next("nothing", 300).await;
    }

    /// What is left of the second copy has another name, or is only a note that nobody can read.
    /// A removal of the service takes it, and the note goes.
    #[tokio::test]
    async fn a_removal_takes_a_copy_that_only_its_note_names() {
        let second = format!("{SIA}-2");
        for note in ["open", "done", "half a rec", "first"] {
            let (engine, state, _handle, dir) = update_mock().await;
            there(&state, &[("main-1", SIA, "running", "")]);
            match note {
                "half a rec" => {
                    let own = dir.path().join(endpoint_key(&engine));
                    std::fs::create_dir_all(&own).unwrap();
                    std::fs::write(own.join(&second), note).unwrap();
                }
                _ => {
                    let mut left = open_deploy(true);
                    left.done = note == "done";
                    if note == "first" {
                        left.old = String::new();
                    } else {
                        let mut new =
                            desktop_container("new-1", "elsewhere", "sha256:new", "running");
                        new["Labels"][LABEL_ATTEMPT] = json!(NEW);
                        new["Labels"][LABEL_INSTANCE] = json!("2");
                        let mut g = state.lock().unwrap();
                        g.containers.insert("elsewhere".to_owned(), new);
                    }
                    engine.settling.write(&second, &left).unwrap();
                }
            }
            remove_by_user(&engine).await.unwrap();
            assert!(ids(&state).is_empty(), "{note}: {:?}", ids(&state));
            assert!(!engine.settling.pending(&second), "{note}");
        }
    }

    /// The first container of the service `sia-hostd-2` has the name of the second copy of
    /// `sia-hostd`. A note about it that nobody can read is not about that copy.
    #[tokio::test]
    async fn a_note_of_a_service_with_a_number_in_its_name_is_no_copy() {
        let second = format!("{SIA}-2");
        let (engine, state, _handle, dir) = update_mock().await;
        let mut other = desktop_container("other-1", &second, "sha256:x", "running");
        other["Labels"][LABEL_SERVICE] = json!("sia-hostd-2");
        (state.lock().unwrap().containers).insert(second.clone(), other);
        let own = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(&second), "half a rec").unwrap();
        remove_by_user(&engine).await.unwrap();
        assert_eq!(
            ids(&state).into_keys().collect::<Vec<_>>(),
            std::slice::from_ref(&second)
        );
        assert!(engine.settling.pending(&second));
    }

    /// The wallet file was written, and nobody could read it back. It changes back only while the
    /// container that uses it is down. Otherwise it stays, and the user is told.
    #[tokio::test]
    async fn a_wallet_that_cannot_be_read_back_stays_under_a_container_that_runs() {
        for status in ["running", "exited"] {
            let (engine, state, _handle, _dir) = update_mock().await;
            {
                let mut g = state.lock().unwrap();
                g.containers.get_mut(SIA).unwrap()["Status"] = json!(status);
                g.once = Some((
                    "PUT ".into(),
                    Box::new(|g| g.refuse_once = Some("GET ".into())),
                ));
            }
            let mut spec = sia_wallet_spec("import");
            spec.env.insert(ENV_WALLET_PHRASE.to_owned(), phrase());
            let err = deploy_gated(&engine, &spec, open_gate()).await.unwrap_err();
            let (err, up) = (err.to_string(), status == "running");
            assert!(err.contains("could not be read back"), "{err}");
            assert_eq!(err.contains("stays in"), up, "{err}");
            assert_eq!(wallet_file(&state.lock().unwrap()), up);
            assert_eq!(requests_with(&state, "PUT "), if up { 1 } else { 2 });
            assert_only_the_old_one_of(&state, status);
        }
    }

    /// The old container was made again, and somebody gives it a name of their own while the new
    /// one is removed. It keeps that name.
    #[tokio::test]
    async fn an_undo_leaves_a_name_that_somebody_gave_during_it() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "exited", NEW),
                ("old-9", ASIDE, "exited", OLD),
            ],
        );
        noted(&engine, false);
        state.lock().unwrap().once = Some((
            "DELETE /v1.45/containers/new-1".into(),
            Box::new(|g| give_name(g, ASIDE, "kept-by-me")),
        ));
        recover(&engine, open_gate()).await.unwrap_err();
        assert_eq!(ids(&state).into_keys().collect::<Vec<_>>(), ["kept-by-me"]);
        assert_eq!(requests_with(&state, "/rename"), 0);
        assert!(engine.settling.pending(SIA));
    }

    /// One note about the service cannot be read, so any of its containers can be the old one of
    /// a deploy that is done: no restart policy is given back.
    #[tokio::test]
    async fn a_hold_gives_no_policy_back_while_a_note_cannot_be_read() {
        let (engine, state, _handle, dir) = update_mock().await;
        engine.set_holds_dir(&dir.path().join("holds"));
        let direct = FakeDirectStart::default();
        direct.refuse("proxied_only");
        {
            let mut g = state.lock().unwrap();
            let c = g.containers.get_mut(SIA).unwrap();
            c["Status"] = json!("exited");
            c["HostConfig"]["RestartPolicy"] = json!({"Name": "unless-stopped"});
        }
        let hold = async || {
            settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            held_state(&state)[0].2.clone()
        };
        assert_eq!(hold().await, "no");
        direct.allow();
        let own = dir.path().join(endpoint_key(&engine));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(SIA), "half a rec").unwrap();
        assert_eq!(hold().await, "no");
        std::fs::remove_file(own.join(SIA)).unwrap();
        for copy in ["cashpilot-sia-hostd-2", "cashpilot-sia-hostd-12"] {
            std::fs::write(own.join(copy), "half a rec").unwrap();
            assert_eq!(hold().await, "no", "{copy}");
            std::fs::remove_file(own.join(copy)).unwrap();
        }
        for other in ["cashpilot-other", "cashpilot-sia-hostd-too"] {
            std::fs::write(own.join(other), "half a rec").unwrap();
        }
        assert_eq!(hold().await, "unless-stopped", "other services");
    }

    /// Docker does not show the container that the user stops. The one that its last deploy
    /// replaced can run all the same, so that deploy is finished.
    #[tokio::test]
    async fn a_stop_that_finds_nothing_ends_the_old_one_all_the_same() {
        let (engine, state, _handle, _dir) = update_mock().await;
        there(
            &state,
            &[
                ("new-1", SIA, "exited", NEW),
                ("old-1", ASIDE, "running", OLD),
            ],
        );
        noted(&engine, true);
        state.lock().unwrap().refuse_once = Some(format!("/{SIA}/json"));
        by_hand(&engine, "stop", 1, open_gate()).await.unwrap_err();
        assert!(running(&state).is_empty());
        assert!(!engine.settling.pending(SIA));
    }

    /// A recovery under the lock of another service asks Docker nothing.
    #[tokio::test]
    async fn a_recovery_needs_the_lock_before_it_asks_docker() {
        let (engine, state, _handle, _dir) = update_mock().await;
        let (held, _g) = SlugLocker::new().try_lock("another").unwrap();
        let cancel = CancellationToken::new();
        let done = engine.recover_deploy(&held, "sia-hostd", SIA, open_gate(), false, cancel);
        done.await.unwrap_err();
        assert!(state.lock().unwrap().requests.is_empty());
    }

    /// "Done" cannot be written, and the note on the disk is about another deploy by then. That
    /// one says nothing about this one, so nothing is undone by it.
    #[tokio::test]
    async fn a_deploy_is_not_undone_by_the_note_of_another_one() {
        let (engine, state, _handle, dir) = update_mock().await;
        let file = dir.path().join(endpoint_key(&engine)).join(SIA);
        state.lock().unwrap().once = Some((
            "/cid-0001/start".into(),
            Box::new(move |_| {
                std::fs::create_dir(file.with_file_name(format!("{SIA}+new"))).unwrap();
                let other = serde_json::to_string(&open_deploy(true)).unwrap();
                std::fs::write(&file, other).unwrap();
            }),
        ));
        let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
        assert!(err.unwrap_err().to_string().contains("could not be noted"));
        assert_eq!(state.lock().unwrap().containers.len(), 2);
        assert_eq!(requests_with(&state, "DELETE"), 0);
    }

    /// The marks of the holds and the notes of the deploys get the same folder. They do not take
    /// each other for their own.
    #[tokio::test]
    async fn holds_and_notes_can_have_one_folder() {
        let (engine, state, _handle, dir) = update_mock().await;
        engine.set_holds_dir(dir.path());
        let direct = FakeDirectStart::default();
        direct.refuse("proxied_only");
        noted(&engine, true);
        // Docker has no container with this name.
        let second = format!("{SIA}-2");
        engine.settling.write(&second, &open_deploy(true)).unwrap();
        state.lock().unwrap().containers.get_mut(SIA).unwrap()["HostConfig"]["RestartPolicy"] =
            json!({"Name": "unless-stopped"});
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        assert!(!engine.holds.is_empty());
        let cancel = CancellationToken::new();
        engine.direct_slugs(true, cancel).await.unwrap();
        let notes = engine.settling.all().notes;
        let names: Vec<_> = notes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, [SIA, &second]);
        assert!(matches!(notes[0].note, Unfinished::Done(_)));
        assert!(matches!(notes[1].note, Unfinished::Open(_)));
    }

    /// The files in `dir` and its folders, by path.
    fn files(dir: &std::path::Path) -> Vec<String> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let (path, name) = {
                let entry = entry.unwrap();
                (entry.path(), entry.file_name().into_string().unwrap())
            };
            if path.is_dir() {
                all.extend(files(&path).iter().map(|file| format!("{name}/{file}")));
            } else {
                all.push(name);
            }
        }
        all.sort();
        all
    }

    /// The app after its next start, for the same Docker at `host`, with the notes in `dir`.
    fn next_start(
        engine: &DockerEngine,
        dir: &tempfile::TempDir,
        at: Option<&str>,
    ) -> DockerEngine {
        let mut endpoint = engine.endpoint().unwrap();
        if let (EndpointTarget::Tcp { host, .. }, Some(at)) = (&mut endpoint.target, at) {
            at.clone_into(host);
            endpoint.given = format!("tcp://{at}:2375");
        }
        let later = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        later.set_settling_dir(dir.path().to_path_buf());
        later.set_holds_dir(&dir.path().join("holds"));
        later.with_settle_timing(fast_timing())
    }

    /// Another Docker answers at the same address, with a container of the same name. The note of
    /// the first one is no news for it, and is still there when the first one is back.
    #[tokio::test]
    async fn another_docker_at_the_same_address_has_notes_of_its_own() {
        let (engine, state, _handle, dir) = update_mock().await;
        set_aside(&state, "running");
        leave_open(&engine);
        let note = [format!("{}/{SIA}", folder_of(&engine, MOCK_ID))];
        assert_eq!(files(dir.path()), note);
        let first = std::mem::take(&mut state.lock().unwrap().containers);
        {
            let mut g = state.lock().unwrap();
            g.daemon_id = Some("another".into());
            let c = desktop_container("other-1", SIA, "sha256:old", "running");
            g.containers.insert(SIA.to_owned(), c);
        }
        let done = recover(&engine, open_gate()).await.unwrap();
        assert_eq!(done, (String::new(), false));
        by_hand(&engine, "restart", 1, open_gate()).await.unwrap();
        deploy_gated(&engine, &direct_spec(1), open_gate())
            .await
            .unwrap();
        assert_eq!(engine.take_warnings(), Vec::<String>::new());
        assert_eq!(files(dir.path()), note);
        {
            let mut g = state.lock().unwrap();
            g.daemon_id = None;
            g.containers = first;
        }
        recover(&engine, open_gate()).await.unwrap();
        assert_eq!(ids(&state)[SIA], "old-1");
        assert_eq!(running(&state), [SIA]);
        assert!(files(dir.path()).is_empty());
    }

    /// One Docker with two addresses. A deploy is cut off through the first one, and undone
    /// through the second one: both use the folder of its ID.
    #[tokio::test]
    async fn a_docker_with_two_addresses_has_one_folder() {
        let (engine, state, _handle, dir) = update_mock().await;
        state.lock().unwrap().hold =
            Some(("/containers/create".into(), Duration::from_millis(100)));
        let spec = direct_spec(1);
        let cut = async {
            while requests_with(&state, "/containers/create") == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            done = deploy_gated(&engine, &spec, open_gate()) => panic!("{done:?}"),
            () = cut => {}
        }
        assert_eq!(running(&state), Vec::<String>::new());
        let EndpointTarget::Tcp { host, .. } = engine.endpoint().unwrap().target else {
            panic!("not the fake one");
        };
        let second = memory_net::MemoryListener::second_name(&host);
        let later = next_start(&engine, &dir, Some(&second));
        assert_ne!(
            later.endpoint().unwrap().target.key(),
            engine.endpoint().unwrap().target.key()
        );
        let note = [format!("{}/{SIA}", folder_of(&engine, MOCK_ID))];
        assert_eq!(files(dir.path()), note);
        assert!(note[0].starts_with(&folder_of(&later, MOCK_ID)));
        recover(&later, open_gate()).await.unwrap();
        assert_eq!(ids(&state)[SIA], "old-1");
        assert_eq!(running(&state), [SIA]);
        assert!(files(dir.path()).is_empty());
    }

    /// The ID of the engine changes, and its containers stay. A note is found by the container it
    /// replaced, by the attempt that it made, or by what was made again from the old one. It goes
    /// from the folder where it is.
    #[tokio::test]
    async fn a_note_is_found_after_the_id_of_the_engine_changed() {
        for by in ["old", "attempt", "made again"] {
            let (engine, state, _handle, dir) = update_mock().await;
            let old = if by == "made again" { "old-9" } else { "old-1" };
            let all = [("new-1", SIA, "running", NEW), (old, ASIDE, "exited", OLD)];
            there(&state, if by == "attempt" { &all[..1] } else { &all });
            if by == "attempt" {
                let mut first = open_deploy(false);
                (first.old, first.old_attempt) = Default::default();
                engine.settling.write(SIA, &first).unwrap();
            } else {
                noted(&engine, false);
                state.lock().unwrap().containers.remove(SIA);
            }
            state.lock().unwrap().daemon_id = Some("after an upgrade".into());
            let later = next_start(&engine, &dir, None);
            // The guard goes by the list alone, before any session.
            if by == "attempt" {
                assert!(may_start(&later, &state).is_empty(), "{by}");
            }
            recover(&later, open_gate()).await.unwrap();
            match by {
                "attempt" => assert!(ids(&state).is_empty(), "{by}"),
                _ => assert_eq!(ids(&state)[SIA], old, "{by}"),
            }
            if by == "old" {
                assert_eq!(running(&state), [SIA]);
            }
            assert!(
                files(dir.path()).is_empty(),
                "{by}: {:?}",
                files(dir.path())
            );
        }
    }

    /// Its note is in the folder of an engine that this one is not known to be, and no container
    /// here is in it: the app stopped before the create. Nothing is undone, nothing is held up,
    /// and the note stays.
    #[tokio::test]
    async fn a_note_without_a_container_holds_nothing_up() {
        let (engine, state, _handle, dir) = update_mock().await;
        let mut first = open_deploy(false);
        (first.old, first.attempt) = (String::new(), "never made".into());
        engine.settling.write(SIA, &first).unwrap();
        let note = files(dir.path());
        state.lock().unwrap().daemon_id = Some("after an upgrade".into());
        let later = next_start(&engine, &dir, None);
        recover(&later, open_gate()).await.unwrap();
        assert_eq!(ids(&state)[SIA], "old-1");
        assert_eq!(may_start(&later, &state), [(SIA.to_owned(), true)]);
        by_hand(&later, "restart", 1, open_gate()).await.unwrap();
        deploy_gated(&later, &direct_spec(1), open_gate())
            .await
            .unwrap();
        assert_eq!(files(dir.path()), note);
        // The next deploy of the same copy is noted in the folder of this engine.
        noted(&later, false);
        assert_eq!(files(dir.path()).len(), 2);
    }

    /// Something elsewhere cannot be read: a whole folder, or the note about this name. It can say
    /// that the previous container is still needed, so that one is not removed, no deploy goes over
    /// it, and the guard starts nothing. What does not touch it goes on.
    #[tokio::test]
    async fn what_cannot_be_read_elsewhere_protects_the_previous_container() {
        for whole in [true, false] {
            for text in ["", "half a rec"] {
                let (engine, state, _handle, dir) = update_mock().await;
                let elsewhere = dir.path().join(folder_of(&engine, "another"));
                let file = if whole {
                    elsewhere.clone()
                } else {
                    std::fs::create_dir(&elsewhere).unwrap();
                    elsewhere.join(SIA)
                };
                std::fs::write(&file, text).unwrap();
                set_aside(&state, "running");
                let before = ids(&state);
                let err = recover(&engine, open_gate()).await.unwrap_err().to_string();
                assert!(err.contains(&folder_of(&engine, "another")), "{err}");
                deploy_gated(&engine, &direct_spec(1), open_gate())
                    .await
                    .unwrap_err();
                assert_eq!(ids(&state), before);
                for never in ["DELETE", "/stop", "/rename", "/containers/create"] {
                    assert_eq!(requests_with(&state, never), 0, "{whole}, {text}: {never}");
                }
                state.lock().unwrap().containers.remove(ASIDE);
                assert!(may_start(&engine, &state).is_empty(), "{whole}, {text}");
                // The user can start it, and deploy it when nothing is set aside.
                by_hand(&engine, "restart", 1, open_gate()).await.unwrap();
                deploy_gated(&engine, &direct_spec(1), open_gate())
                    .await
                    .unwrap();
                // Another name is held up only by a whole folder.
                let other = desktop_container("two-1", "cashpilot-sia-hostd-2", "x", "exited");
                let mut g = state.lock().unwrap();
                g.containers.clear();
                g.containers.insert("cashpilot-sia-hostd-2".into(), other);
                g.containers.get_mut("cashpilot-sia-hostd-2").unwrap()["Labels"][LABEL_INSTANCE] =
                    json!("2");
                drop(g);
                assert_eq!(may_start(&engine, &state).is_empty(), whole, "{text}");
            }
        }
    }

    /// [`DockerEngine::settled`], as the health check and the retry of a failed start ask it.
    async fn app_may_start(engine: &DockerEngine, id: &str) -> Result<bool, ContainerError> {
        let session = engine.open_engine_session().await?;
        let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
        let settled = engine.settled(&session, &held, id).await;
        settled.map(|proof| proof.is_some())
    }

    /// One that runs only behind the filter of the LAN fence is not started by the app itself
    /// without it, also when only the catalog says so.
    #[tokio::test]
    async fn the_app_itself_starts_nothing_gated_without_the_filter() {
        for (labelled, gated) in [(false, false), (false, true), (true, false)] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            let id = {
                let mut g = state.lock().unwrap();
                let c = g.containers.get_mut(SIA).unwrap();
                if labelled {
                    c["Labels"][LABEL_FENCE_GATED] = json!("true");
                }
                c["Id"].as_str().unwrap().to_owned()
            };
            let session = engine.open_engine_session().await.unwrap();
            let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
            let settled = engine.settled(&session, &held, &id).await;
            let gate = StartGate {
                direct: direct.as_ref(),
                leaving: None,
                fence_network: None,
                container: None,
            };
            let started = engine.start_settled(settled.unwrap().unwrap(), gate, gated);
            let may = !labelled && !gated;
            assert_eq!(started.await.is_ok(), may, "{labelled} {gated}");
            assert_eq!(requests_with(&state, "/start"), usize::from(may));
        }
    }

    /// The app itself starts nothing while a folder or a note elsewhere cannot be read. The user
    /// can.
    #[tokio::test]
    async fn the_app_itself_waits_for_what_cannot_be_read_elsewhere() {
        for whole in [true, false] {
            let (engine, state, _handle, dir) = update_mock().await;
            assert!(app_may_start(&engine, "old-1").await.unwrap());
            let elsewhere = dir.path().join(folder_of(&engine, "another"));
            if whole {
                std::fs::write(&elsewhere, "").unwrap();
            } else {
                std::fs::create_dir(&elsewhere).unwrap();
                std::fs::write(elsewhere.join(SIA), "half a rec").unwrap();
            }
            assert!(!app_may_start(&engine, "old-1").await.unwrap(), "{whole}");
            by_hand(&engine, "restart", 1, open_gate()).await.unwrap();
            assert_eq!(requests_with(&state, "/restart"), 1, "{whole}");
        }
    }

    /// There is a note elsewhere, and Docker does not list the containers that would say whose it
    /// is. Nobody starts anything then.
    #[tokio::test]
    async fn without_a_list_a_note_elsewhere_is_not_passed_over() {
        let (engine, state, _handle, dir) = update_mock().await;
        there(&state, &[("new-1", SIA, "exited", NEW)]);
        let mut first = open_deploy(false);
        first.old = String::new();
        engine.settling.write(SIA, &first).unwrap();
        state.lock().unwrap().daemon_id = Some("after an upgrade".into());
        let later = next_start(&engine, &dir, None);
        let refuse = || state.lock().unwrap().refuse_once = Some("/containers/json".into());
        refuse();
        let err = app_may_start(&later, "new-1").await.unwrap_err();
        assert!(err.to_string().contains("refused once"), "{err}");
        refuse();
        let (held, _g) = SlugLocker::new().try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
        let start = later.start(&held, "sia-hostd", 1, open_gate(), cancel);
        let err = start.await.unwrap_err();
        assert!(err.to_string().contains("refused once"), "{err}");
        assert_eq!(requests_with(&state, "/start"), 0);
        // With the list it is found.
        assert!(!app_may_start(&later, "new-1").await.unwrap());
    }

    /// A service was copied to another engine with its labels. The note of the first engine is
    /// about the deploy there, and is still there when that one is back.
    #[tokio::test]
    async fn a_copy_on_another_engine_does_not_end_a_note() {
        for done in [false, true] {
            let (engine, state, _handle, dir) = update_mock().await;
            noted(&engine, done);
            let note = files(dir.path());
            state.lock().unwrap().daemon_id = Some("another".into());
            there(&state, &[("copy-1", SIA, "running", OLD)]);
            let later = next_start(&engine, &dir, None);
            recover(&later, open_gate()).await.unwrap();
            assert_eq!(files(dir.path()), note, "{done}");
            assert_eq!(may_start(&later, &state), [(SIA.to_owned(), true)]);
        }
    }

    /// Proxy-only is off again, but a folder or a note cannot be read, so nobody knows whether a
    /// deploy replaced the container. It keeps the policy "no", and the user reads why. The next
    /// pass gives the policy back.
    #[tokio::test]
    async fn a_policy_that_cannot_be_given_back_is_said() {
        for (at, says) in [
            (
                "folder",
                "Give CashPilot Club Desktop access to that folder",
            ),
            ("note", "Choose Remove for cashpilot-sia-hostd"),
        ] {
            let have = [(SIA, "exited", "unless-stopped")];
            let (engine, state, direct, dir) = hold_mock(&have).await;
            let notes = dir.path().join("notes");
            engine.set_settling_dir(notes.clone());
            settle(&engine, &state, &direct, false, false)
                .await
                .unwrap();
            assert_eq!(held_state(&state), [row(SIA, "exited", "no")]);
            direct.allow();
            let broken = if at == "folder" {
                std::fs::create_dir(&notes).unwrap();
                notes.join(folder_of(&engine, "another"))
            } else {
                let own = notes.join(endpoint_key(&engine));
                std::fs::create_dir_all(&own).unwrap();
                own.join(SIA)
            };
            std::fs::write(&broken, "half a rec").unwrap();
            let left = settle(&engine, &state, &direct, false, false)
                .await
                .unwrap()
                .left;
            assert_eq!(left.len(), 1, "{at}: {left:?}");
            assert!(left[0].contains(&*broken.to_string_lossy()), "{left:?}");
            assert!(left[0].contains(says), "{left:?}");
            assert_eq!(held_state(&state), [row(SIA, "exited", "no")]);
            std::fs::remove_file(&broken).unwrap();
            let done = settle(&engine, &state, &direct, false, false).await;
            assert!(done.unwrap().left.is_empty(), "{at}");
            assert_eq!(held_state(&state), [row(SIA, "exited", "unless-stopped")]);
        }
    }

    /// The marks of a hold count after the ID of the engine changed too: the policy is given back,
    /// the guard is told of the stop, and both marks go from the folder where they are.
    #[tokio::test]
    async fn the_marks_of_a_hold_are_found_after_the_id_of_the_engine_changed() {
        let have = [(SIA, "running", "unless-stopped")];
        for allowed in [true, false] {
            let (engine, state, direct, dir) = hold_mock(&have).await;
            settle(&engine, &state, &direct, true, true).await.unwrap();
            assert_eq!(held_state(&state), [row(SIA, "exited", "no")]);
            let old = folder_of(&engine, MOCK_ID);
            let marks = ["policy", "stops"].map(|kind| format!("{kind}/{old}/id-0"));
            assert_eq!(files(dir.path()), marks);
            state.lock().unwrap().daemon_id = Some("after an upgrade".into());
            let later = later_start(&engine, &dir);
            let open = later.open_stops();
            assert_eq!(open, Ok(BTreeSet::from(["id-0".to_owned()])));
            if allowed {
                direct.allow();
            }
            settle(&later, &state, &direct, !allowed, false)
                .await
                .unwrap();
            if allowed {
                assert_eq!(held_state(&state)[0].2, "unless-stopped");
                assert!(files(dir.path()).is_empty(), "{:?}", files(dir.path()));
            } else {
                assert_eq!(requests_with(&state, &format!("NOTE {SIA} true")), 1);
                assert_eq!(files(dir.path()), marks[..1]);
            }
        }
    }

    /// A mark of a container that this engine does not list stays, also when the engine has none
    /// at all: it can be of another Docker. The folder of its own is tidied.
    #[tokio::test]
    async fn the_marks_of_another_engine_stay() {
        let (engine, state, direct, dir) = hold_mock(&[(SIA, "exited", "always")]).await;
        settle(&engine, &state, &direct, false, false)
            .await
            .unwrap();
        let mark = files(dir.path());
        assert_eq!(mark.len(), 1);
        {
            let mut g = state.lock().unwrap();
            g.containers.clear();
            g.daemon_id = Some("another".into());
        }
        let cancel = CancellationToken::new();
        engine.direct_slugs(true, cancel.clone()).await.unwrap();
        assert_eq!(files(dir.path()), mark);
        state.lock().unwrap().daemon_id = None;
        engine.direct_slugs(true, cancel).await.unwrap();
        assert!(files(dir.path()).is_empty());
    }

    /// The folder of another engine with marks cannot be read. The hold says so, no stop is taken
    /// for told, and the guard starts nothing.
    #[tokio::test]
    async fn marks_elsewhere_that_cannot_be_read_are_told() {
        for kind in ["stops", "policy"] {
            let (engine, _state, _direct, dir) = hold_mock(&[(SIA, "exited", "no")]).await;
            let elsewhere = dir.path().join(kind);
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::fs::write(elsewhere.join(folder_of(&engine, "another")), "").unwrap();
            let cancel = CancellationToken::new();
            let found = engine.direct_slugs(false, cancel).await.unwrap();
            assert_eq!(found.left.len(), 1, "{found:?}");
            assert_eq!(engine.open_stops().is_err(), kind == "stops");
            let unknown = engine.holds.is_untold("id-0").is_none();
            assert_eq!(unknown, kind == "stops");
        }
    }

    /// Another Docker answers at the address while a deploy waits for its create. The deploy goes
    /// on with the first one, and all that it notes is in the folder of that one.
    #[tokio::test]
    async fn a_deploy_notes_to_its_end_where_it_began() {
        let (engine, state, _handle, dir) = update_mock().await;
        {
            let mut g = state.lock().unwrap();
            g.hold = Some(("/containers/create".into(), Duration::from_millis(100)));
            // Its last step fails, so that the note stays.
            g.refuse_delete_once = Some("old-1".into());
        }
        let meanwhile = async {
            while requests_with(&state, "/containers/create") == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            state.lock().unwrap().daemon_id = Some("another".into());
            let cancel = CancellationToken::new();
            engine.direct_slugs(true, cancel).await.unwrap();
            assert_eq!(endpoint_key(&engine), folder_of(&engine, "another"));
        };
        let spec = direct_spec(1);
        let deploy = deploy_gated(&engine, &spec, open_gate());
        let (done, ()) = tokio::join!(deploy, meanwhile);
        done.unwrap();
        let first = folder_of(&engine, MOCK_ID);
        assert_eq!(files(dir.path()), [format!("{first}/{SIA}")]);
        let note = engine.settling.on(&first).unfinished(SIA);
        assert!(matches!(note, Unfinished::Done(_)), "{note:?}");
    }

    /// Reading never makes a folder for notes.
    #[tokio::test]
    async fn a_look_makes_no_folder() {
        let (engine, _state, _handle, dir) = update_mock().await;
        let engine = next_start(&engine, &dir, None);
        let cancel = CancellationToken::new;
        assert!(ContainerRuntime::status(&engine, cancel()).await.available);
        engine.list(cancel()).await.unwrap();
        engine.direct_slugs(true, cancel()).await.unwrap();
        engine.open_stops().unwrap();
        recover(&engine, open_gate()).await.unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    mod secret_files;
}
