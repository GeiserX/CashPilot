//! Real Docker Engine client (`cashpilot-docker-engine`), implementing B19b rows
//! R35 (Unix socket, Windows npipe, TCP/TLS, SSH), R41 (container drift detection),
//! and R42 (host GPU detection for miners).

#![deny(unsafe_code)]

pub mod api;
pub mod drift;
pub mod gpu;
pub mod host;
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
    DeployContext, FENCE_DNS, FENCE_NETWORK, LABEL_NETWORK_MODE_HINT, is_volumes_left,
    only_on_fence, recover_set_aside, remove_set_aside,
};
pub use drift::{
    CatalogDockerSpec, CatalogEnvField, CatalogUdpPortRange, CatalogUiPort, ContainerShape,
    DEFAULT_STOP_TIMEOUT_SECS, LABEL_DEPLOYED_BY, OWN_IMAGE_PREFIX, image_for_arch, loose_mounts,
    normalize_arch_family, shape_drift, shape_fingerprint,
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
    SettlingMarks, is_image_update_undone,
};
pub use transport::{DIAL_TIMEOUT, HttpResponse, PinnedConnection, TransportError};
pub use wallet::{
    ENV_WALLET_PHRASE, ENV_WALLET_STORED, LABEL_SEED_FILE_HINT, LABEL_WALLET_HELPER,
    LABEL_WALLET_MODE_HINT, SIA_WORDS, SeedFileHint, WALLET_GENERATE, WALLET_IMPORT, WALLET_KEEP,
    check_wallet_request, normalize_phrase, phrase_problem,
};

use cashpilot_desktop_app::{
    BoundContainerSession, BoxFuture, ContainerDetails, ContainerError, ContainerEvent,
    ContainerInfo, ContainerRuntime, ContainerStats, DeploySpec, DirectHold, DirectServices,
    DirectSettled, HeldSlug, RemovalPlan, RemoveOptions, RuntimeStatus, StartGate, StopNote,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Production Docker Engine implementation of [`ContainerRuntime`].
#[derive(Debug, Clone)]
pub struct DockerEngine {
    endpoint: ResolvedEndpoint,
    env: ResolveEnv,
    settling: Arc<SettlingMarks>,
    holds: Arc<HoldMarks>,
    timing: SettleTiming,
}

impl DockerEngine {
    /// Resolve the Docker endpoint from the current process environment.
    pub fn from_env() -> Result<Self, HostError> {
        let env = ResolveEnv::from_process();
        let endpoint = resolve_endpoint_with(&env)?;
        Ok(Self::with_endpoint(endpoint, env))
    }

    /// Construct a `DockerEngine` pointing at an explicit [`ResolvedEndpoint`].
    pub fn with_endpoint(endpoint: ResolvedEndpoint, env: ResolveEnv) -> Self {
        Self {
            endpoint,
            env,
            settling: Arc::new(SettlingMarks::default()),
            holds: Arc::new(HoldMarks::default()),
            timing: SettleTiming::default(),
        }
    }

    /// Keep image-update check-period marks in `dir`, so an update the app did not see
    /// through is undone at the next deploy (Go `settlingMarks`, `settling.go`, kept in
    /// `<data>/image_update_settling` by `app.go:304`). Without a folder the marks live in
    /// memory only.
    pub fn set_settling_dir(&self, dir: std::path::PathBuf) {
        self.settling.set_dir(dir);
    }

    /// Keep in `dir` which containers got the restart policy `no` from
    /// [`ContainerRuntime::settle_direct`], so that a later start of the app can give it back,
    /// and, in its folder `stops`, which ones it stopped without the fence's guard knowing.
    /// Each endpoint has a folder of its own: a container that one engine does not list can
    /// still exist on another.
    pub fn set_holds_dir(&self, dir: &std::path::Path) {
        let endpoint = Sha256::digest(self.endpoint.given.as_bytes());
        let endpoint = hex::encode(endpoint);
        self.holds.untold.set_dir(dir.join("stops").join(&endpoint));
        self.holds.policy.set_dir(dir.join(endpoint));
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

    /// Return the resolved endpoint metadata.
    pub fn endpoint(&self) -> &ResolvedEndpoint {
        &self.endpoint
    }

    /// Open a checked single-connection [`EngineSession`].
    pub async fn open_engine_session(&self) -> Result<EngineSession, ContainerError> {
        EngineSession::open(&self.endpoint.target, &self.endpoint.api_version, &self.env)
            .await
            .map_err(api::map_session_err)
    }

    /// Inspect all Desktop-managed containers into [`ContainerShape`] values (R41).
    pub async fn container_shapes(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<ContainerShape>, ContainerError> {
        check_cancel(&cancel)?;
        let session = self.open_engine_session().await?;
        let res = api::container_shapes(&session).await;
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
        let facts = api::get_daemon_facts(&session, &self.endpoint.target.display_uri()).await;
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
}

impl BoundContainerSession for DockerBoundSession {
    fn session_id(&self) -> &str {
        self.session.session_id()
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
            api::remove_container_with_plan(&self.session, plan, instance, opts, &cancel).await
        })
    }

    fn copies<'a>(
        &'a self,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<u32>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            api::list_copy_indices(&self.session, slug).await
        })
    }

    fn remove_copy<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        copy_index: u32,
        stop_timeout_secs: u32,
        volumes: &'a [String],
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
                &cancel,
            )
            .await
        })
    }

    fn remove_all_proxied<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<String>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            held.verify(slug)?;
            api::remove_all_proxied_for_slug(&self.session, slug, &cancel).await
        })
    }
}

impl ContainerRuntime for DockerEngine {
    fn container_shapes(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerShape>, ContainerError>> {
        Box::pin(DockerEngine::container_shapes(self, cancel))
    }

    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return RuntimeStatus {
                    available: false,
                    kind: "docker".to_owned(),
                    reason: "cancelled".to_owned(),
                    message: "Status check cancelled".to_owned(),
                    context: self.endpoint.context.clone(),
                    ..RuntimeStatus::default()
                };
            }
            match self.open_engine_session().await {
                Ok(session) => {
                    let version = api::get_version(&session)
                        .await
                        .map(|v| v.version)
                        .unwrap_or_default();
                    let mut tools = BTreeMap::new();
                    tools.insert("daemon.host".to_owned(), self.endpoint.target.display_uri());
                    if let Ok(info) = api::get_info(&session).await {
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
                        available: true,
                        native_available: false,
                        kind: "docker".to_owned(),
                        reason: "ready".to_owned(),
                        message: "Docker Engine is ready".to_owned(),
                        version,
                        context: self.endpoint.context.clone(),
                        tools,
                        ..RuntimeStatus::default()
                    }
                }
                Err(err) => RuntimeStatus {
                    available: false,
                    native_available: false,
                    kind: "docker".to_owned(),
                    reason: "unreachable".to_owned(),
                    message: err.to_string(),
                    context: self.endpoint.context.clone(),
                    ..RuntimeStatus::default()
                },
            }
        })
    }

    fn list(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::list_managed_containers(&session).await;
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
            let session = self.open_engine_session().await?;
            let ctx = DeployContext {
                settling: &self.settling,
                timing: &self.timing,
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
            let session = self.open_engine_session().await?;
            let res = api::inspect_container(&session, slug, instance).await;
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
            let session = self.open_engine_session().await?;
            let res = api::fetch_container_stats(&session).await;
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
            let session = self.open_engine_session().await?;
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
            let session = self.open_engine_session().await?;
            // Go passes ctx into each engine call of Start (runtime.go:839-853): a cancel
            // while the session opens or the start runs sends no further request.
            let res = api::cancellable(
                &cancel,
                api::start_managed_container(&session, slug, instance, gate, &self.holds),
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
            // Go passes ctx into each engine call of Stop (runtime.go:794-830).
            let res = api::cancellable(
                &cancel,
                api::stop_managed_container(&session, slug, instance, timeout_secs, note),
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
            let session = self.open_engine_session().await?;
            // Go passes ctx into each engine call of Restart (runtime.go:943-957).
            let res = api::cancellable(
                &cancel,
                api::restart_managed_container(
                    &session,
                    slug,
                    instance,
                    gate,
                    timeout_secs,
                    &self.holds,
                ),
            )
            .await;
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
            let session = self.open_engine_session().await?;
            let res = api::cancellable(&cancel, api::direct_slugs(&session, &self.holds)).await;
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
            let session = self.open_engine_session().await?;
            let settle = api::settle_direct(&session, slug, hold, &self.holds);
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
            let session = EngineSession::open_cancellable(
                &self.endpoint.target,
                &self.endpoint.api_version,
                &self.env,
                &cancel,
            )
            .await?;
            let res =
                api::remove_container_with_plan(&session, plan, instance, opts, &cancel).await;
            session.close().await;
            res
        })
    }

    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let session = self.open_engine_session().await?;
            let res = api::plan_container_removal(&session, slug, instance, critical).await;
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
            let bound: Box<dyn BoundContainerSession> = Box::new(DockerBoundSession {
                session: Arc::new(session.without_reconnect()),
            });
            Ok(bound)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settle::Unfinished;
    use bytes::Bytes;
    use cashpilot_desktop_app::{
        FakeDirectStart, FakeLanFence, FenceNetwork, FenceStatus, HoldStep, NOT_ON_NETWORK,
        SlugLocker, open_gate,
    };
    use http::{Method, StatusCode};
    use http_body_util::{BodyExt, Full};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    type Change = Box<dyn FnOnce(&mut MockDaemonState) + Send>;

    #[derive(Default)]
    struct MockDaemonState {
        containers: BTreeMap<String, Value>,
        volumes_deleted: Vec<String>,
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
        /// Every new connection is closed at once, before it is read.
        refuse_connections: bool,
        /// The next container delete whose path contains this is refused, and the
        /// container stays (once).
        refuse_delete_once: Option<String>,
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
        /// The next change of a restart policy is answered as done, and does nothing (once).
        update_ignored_once: bool,
        /// The next request whose `METHOD path` contains this is refused, and nothing
        /// happens (once).
        refuse_once: Option<String>,
        /// Like `refuse_from`, from the first request after `close_once` closed the connection.
        refuse_once_closed: Option<Arc<FakeDirectStart>>,
        /// What changes when `close_once` closed the connection.
        once_closed: Option<fn(&mut MockDaemonState)>,
        /// The daemon's message for a start or restart it answers with 404.
        start_missing: Option<String>,
        /// The daemon's status and message for a stop.
        stop_fails: Option<(u16, String)>,
        /// Each network connect: the network in the path, and the body.
        connects: Vec<(String, Value)>,
        /// The next answer to a GET whose path contains this is over the 32 MiB limit (once).
        huge_once: Option<String>,
    }

    fn mock_image_id(g: &MockDaemonState) -> String {
        g.image_id
            .clone()
            .unwrap_or_else(|| "sha256:img1".to_owned())
    }

    async fn start_mock_daemon() -> (
        DockerEngine,
        Arc<Mutex<MockDaemonState>>,
        tokio::task::JoinHandle<()>,
    ) {
        let state = Arc::new(Mutex::new(MockDaemonState::default()));
        let state_srv = Arc::clone(&state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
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
                                    let held = {
                                        let mut g = st.lock().unwrap();
                                        g.requests.push(line.clone());
                                        if let Some((_, change)) =
                                            g.once.take_if(|(pat, _)| line.contains(pat.as_str()))
                                        {
                                            change(&mut g);
                                        }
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
                host: "127.0.0.1".to_owned(),
                port: addr.port(),
                base_path: String::new(),
                tls: None,
            },
            context: "test-ctx".to_owned(),
            api_version: "1.45".to_owned(),
            named: true,
            given: format!("tcp://127.0.0.1:{}", addr.port()),
        };
        (
            DockerEngine::with_endpoint(endpoint, ResolveEnv::default()),
            state,
            handle,
        )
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
                    "MOCK-DAEMON-1".to_owned()
                };
                drop(g);
                let mut info = json!({
                    "ID": id,
                    "Name": "mock-host",
                    "Architecture": "x86_64",
                    "OSType": "linux"
                });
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
            (Method::GET, p) if p.starts_with("/images/") && p.ends_with("/json") => json_resp(
                StatusCode::OK,
                json!({
                    "Id": mock_image_id(&st.lock().unwrap()),
                    "RepoDigests": ["repo@sha256:localdigest"],
                    "Config": {"Entrypoint": ["/app/run"], "Cmd": []}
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
                        let names = [format!("/{name}")];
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
                    let mut inspect = json!({
                        "Id": c["Id"],
                        "Name": c["Name"],
                        "Image": c["ImageId"].as_str().unwrap_or("sha256:img1"),
                        "State": {
                            "Status": c["Status"],
                            "Running": c["Status"] == "running"
                                || c["Status"] == "paused" && c["StatusOnly"] != true,
                            "Error": c["StateError"].as_str().unwrap_or(""),
                            "RestartCount": c["RestartCount"].as_i64().unwrap_or(0)
                        },
                        "Config": {
                            "Image": c["Image"],
                            "Env": c["Env"],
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
                for (name, c) in g.containers.iter_mut() {
                    if name == target || c["Id"] == target {
                        let gone = exits.is_some() && c["ImageId"].as_str() == exits.as_deref();
                        c["Status"] = json!(if gone { "exited" } else { "running" });
                        return hyper::Response::builder()
                            .status(StatusCode::NO_CONTENT)
                            .body(Full::new(Bytes::new()))
                            .unwrap();
                    }
                }
                json_resp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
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
                        c["Status"] = json!("exited");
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
                            .body(Full::new(Bytes::from(wallet::secret_file_tar(
                                name, content,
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
                // One file per archive: its header names it.
                let name_end = body[..100].iter().position(|&b| b == 0).unwrap_or(100);
                let name = String::from_utf8_lossy(&body[..name_end]).to_string();
                let content = wallet::first_regular_file(body)
                    .unwrap()
                    .unwrap_or_default();
                g.files.insert(format!("{folder}/{name}"), content);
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
                g.containers
                    .retain(|name, c| name != target && c["Id"] != target);
                hyper::Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap()
            }
            (Method::DELETE, p) if p.starts_with("/volumes/") => {
                let vol = p.trim_start_matches("/volumes/").to_owned();
                let mut g = st.lock().unwrap();
                if g.refuse_volumes.contains(&vol) {
                    return json_resp(StatusCode::CONFLICT, json!({"message": "volume is in use"}));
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
            .plan_removal("pawns", 1, Some(&critical), cancel.clone())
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
            .remove_all_proxied(&held_pawns, "pawns", cancel.clone())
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
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(is_volumes_left(&err), "not a volumes-left error: {err}");
        let msg = err.to_string();
        assert!(msg.contains("could not delete volume copy2-a"), "{msg}");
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
            sess.remove_copy(&held, "pawns", 2, 10, &[], cancel.clone()),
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
            .plan_removal("pawns", 1, None, CancellationToken::new())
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
            .plan_removal("pawns", 1, None, CancellationToken::new())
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
            sess.remove_copy(&held, "pawns", 2, 10, &volumes, cancel.clone()),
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
            sess.remove_all_proxied(&held, "pawns", cancel.clone()),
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
            .remove_all_proxied(&held, "pawns", CancellationToken::new())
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
                .remove_all_proxied(&held, "pawns", CancellationToken::new())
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
            .remove_all_proxied(&held, "pawns", CancellationToken::new())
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
            "The new cashpilot-sia-hostd stopped (exited) within its 1 s check, so it was undone. The previous container was put back and is running again."
        );
        assert!(!detail.contains("container operation"), "{detail}");
        assert_eq!(
            err.to_string()
                .matches("container operation failed")
                .count(),
            1,
            "{err}"
        );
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
        assert!(err.to_string().contains("did not describe"), "{err}");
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

    /// R4-1. Go checks the build by image ID (imageupdate.go:120-134 `LatestID` and
    /// `RunningID`, app_image_updates.go:281 `ExpectImage: newImage`, runtime.go:438 and
    /// 689). Desktop's check only sees what `pull` returns, which on a registry pull is the
    /// manifest digest in `RepoDigests`, not the image ID. The engine must accept that
    /// digest as the same build, or every live update aborts as "moved to another build".
    #[tokio::test]
    async fn image_update_accepts_the_digest_the_check_pulled() {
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
        // What `update_service` does: the check's pull gives the build it expects.
        let checked = engine
            .pull("ghcr.io/sia/hostd:2", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(checked, "sha256:localdigest");
        assert_ne!(
            checked, "sha256:new",
            "a registry digest is not the image ID"
        );
        let mut spec = update_spec();
        spec.expect_image = Some(checked);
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
        spec.expect_image = Some("sha256:localdigest".to_owned());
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
                Err(ContainerError::Failed(msg)) if msg.contains("kept, stopped") => {
                    "Failed: kept, stopped".to_owned()
                }
                other => format!("{other:?}"),
            };
            got.push((step, closed, outcome, deleted_old(&state)));
            want.push((step, true, "Failed: kept, stopped".to_owned(), false));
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
            let recovered = recover_set_aside(
                &s,
                "cashpilot-sia-hostd",
                engine.settling.unfinished("cashpilot-sia-hostd"),
                open_gate(),
            )
            .await
            .is_ok();
            s.close().await;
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
            let mark = engine.settling.unfinished("cashpilot-sia-hostd");
            let s = engine.open_engine_session().await.unwrap();
            let note = recover_set_aside(&s, "cashpilot-sia-hostd", mark, open_gate()).await;
            s.close().await;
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
        let s = engine.open_engine_session().await.unwrap();
        let note = recover_set_aside(
            &s,
            "cashpilot-sia-hostd",
            engine.settling.unfinished("cashpilot-sia-hostd"),
            open_gate(),
        )
        .await;
        s.close().await;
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
        let s = engine.open_engine_session().await.unwrap();
        let note = recover_set_aside(
            &s,
            "cashpilot-sia-hostd",
            engine.settling.unfinished("cashpilot-sia-hostd"),
            open_gate(),
        )
        .await;
        s.close().await;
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
                .plan_removal("pawns", 1, None, cancel.clone())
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
            let (engine, state, _handle, dir) = update_mock().await;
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
                assert_eq!(
                    err.contains("are both kept. Choose Remove for this service, keep its data"),
                    case != "not the Desktop's",
                    "{case}: {err}"
                );
                both_stay();
            }
            assert_eq!(requests_with(&state, "DELETE /"), 0, "{case}");
            assert!(dir.path().join(SIA).exists(), "{case}: the mark stays");
            if case == "not the Desktop's" {
                continue;
            }
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let plan = RemovalPlan {
                slug: "sia-hostd".into(),
                ..RemovalPlan::default()
            };
            let cancel = CancellationToken::new();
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
            assert!(!dir.path().join(SIA).exists(), "{case}");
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
            "Docker on a Mac cannot pass an NVIDIA GPU into a container. Run this miner on a Linux or Windows computer with an NVIDIA GPU, for example as a CashPilotClub worker."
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
                "{node}. That render node is gone since CashPilotClub read it: a driver update or a reboot can number them again. Deploy again"
            )),
            "{err}"
        );

        // Any other start error is left as it is.
        state.lock().unwrap().start_error = Some("port is already allocated".to_owned());
        let err = deploy_err!();
        assert!(
            err.contains("port is already allocated") && !err.contains("CashPilotClub"),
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

    /// Go setaside.go:121-196 with an unchecked update (settling.go): the replacement goes,
    /// the old container comes back and runs. Without the mark, a started replacement is
    /// kept and the leftover goes.
    #[tokio::test]
    async fn recovery_undoes_an_update_cut_off_in_its_check() {
        let (engine, state, handle) = start_mock_daemon().await;
        let seed = |state: &Arc<Mutex<MockDaemonState>>| {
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
        };
        let session = engine.open_engine_session().await.unwrap();

        seed(&state);
        for made in [None, Some("another-1".to_owned())] {
            let mark = Unfinished::Deploy { ran: true, made };
            let err = recover_set_aside(&session, "cashpilot-sia-hostd", mark, open_gate())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("are both kept"), "{err}");
            assert_eq!(state.lock().unwrap().containers.len(), 2);
            assert_eq!(requests_with(&state, "DELETE"), 0);
        }
        let cut_off = Unfinished::Deploy {
            ran: true,
            made: Some("new-1".to_owned()),
        };
        let (note, _) = recover_set_aside(&session, "cashpilot-sia-hostd", cut_off, open_gate())
            .await
            .unwrap();
        assert!(note.contains("Undid the update"), "{note}");
        {
            let g = state.lock().unwrap();
            assert_eq!(g.containers.len(), 1);
            assert_eq!(g.containers["cashpilot-sia-hostd"]["Id"], json!("old-1"));
            assert_eq!(
                g.containers["cashpilot-sia-hostd"]["Status"],
                json!("running")
            );
        }

        seed(&state);
        let none = Unfinished::No;
        let (note, _) = recover_set_aside(&session, "cashpilot-sia-hostd", none, open_gate())
            .await
            .unwrap();
        assert!(note.contains("Removed"), "{note}");
        {
            let g = state.lock().unwrap();
            assert_eq!(g.containers.len(), 1);
            assert_eq!(g.containers["cashpilot-sia-hostd"]["Id"], json!("new-1"));
        }
        session.close().await;
        handle.abort();
    }

    /// The old container of a deploy that did not finish, set aside and down, and a container
    /// `new-1` with this status under its name.
    fn set_aside(state: &Arc<Mutex<MockDaemonState>>, holder: &str) {
        let aside = format!("{SIA}-replaced");
        let mut g = state.lock().unwrap();
        g.containers = BTreeMap::from([
            (
                aside.clone(),
                desktop_container("old-1", &aside, "sha256:old", "exited"),
            ),
            (
                SIA.to_owned(),
                desktop_container("new-1", SIA, "sha256:new", holder),
            ),
        ]);
    }

    /// A mark that this crate did not write is a recorded undo with the IDs it is about, or
    /// cannot be read. While the old container is still set aside, a deploy changes nothing
    /// and says why.
    #[tokio::test]
    async fn a_recorded_undo_is_left_to_the_recovery_that_knows_it() {
        for mark in ["{\"id\":\"old-1\"}", "half a rec", "cannot be read"] {
            let (engine, state, _handle, dir) = update_mock().await;
            let file = dir.path().join(SIA);
            if mark == "cannot be read" {
                std::fs::create_dir(&file).unwrap();
            } else {
                std::fs::write(&file, mark).unwrap();
            }
            set_aside(&state, "running");
            let before = holder_of_name(&state);
            let err = deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert!(matches!(err, ContainerError::Conflict(_)), "{mark}: {err}");
            let text = err.to_string();
            assert!(text.contains("is still being undone"), "{mark}: {text}");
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
            assert!(err.contains("did not say the state of"), "{err}");
            assert_eq!(state.lock().unwrap().containers.len(), 2);
            assert_eq!(requests_with(&state, "DELETE"), 0);
        }
    }

    /// Without the ID of the replacement in the mark, a deploy that is cut off later could not
    /// be undone. So it ends before the replacement starts, and the old container is as before,
    /// with a start that asks as every other one.
    #[tokio::test]
    async fn a_replacement_that_cannot_be_noted_never_starts() {
        for (was, refused) in [("running", false), ("running", true), ("exited", false)] {
            let (engine, state, direct, dir) = direct_mock(was).await;
            let blocker = dir.path().join(format!("{SIA}+new"));
            {
                let (file, direct) = (blocker.clone(), Arc::clone(&direct));
                state.lock().unwrap().once = Some((
                    "/containers/create".into(),
                    Box::new(move |_| {
                        std::fs::create_dir(file).unwrap();
                        if refused {
                            direct.refuse("proxied_only");
                        }
                    }),
                ));
            }
            let err = deploy_gated(&engine, &direct_spec(1), direct.gate())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("write settling mark"), "{err}");
            assert_eq!(requests_with(&state, "/cid-0001/start"), 0);
            let after = if refused { "exited" } else { was };
            assert_only_the_old_one(&state, after);
            assert!(!engine.settling.pending(SIA), "{was}");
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
            assert!(err.contains("did not say whether"), "{case}: {err}");
            assert_only_the_old_one(&state, status);
            for never in ["/stop", "/start", "/rename", "/containers/create"] {
                assert_eq!(requests_with(&state, never), 0, "{case}: {never}");
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{case}");
        }
    }

    /// A mark that cannot be removed is said. When the old container cannot be removed either,
    /// the deploy fails: the two together would make the next recovery undo it.
    #[tokio::test]
    async fn a_mark_that_cannot_be_removed_is_not_kept_quiet() {
        for old_stays in [false, true] {
            let (engine, state, _handle, dir) = update_mock().await;
            {
                let file = dir.path().join(SIA);
                state.lock().unwrap().once = Some((
                    "/cid-0001/start".into(),
                    Box::new(move |g| {
                        // A folder is not removed like a file.
                        std::fs::remove_file(&file).unwrap();
                        std::fs::create_dir(&file).unwrap();
                        g.refuse_delete_once = old_stays.then(|| "old-1".into());
                    }),
                ));
            }
            let said = Mutex::new(String::new());
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let progress = |text: &str| said.lock().unwrap().push_str(text);
            let cancel = CancellationToken::new();
            let done = engine
                .deploy(&held, &direct_spec(1), open_gate(), &progress, cancel)
                .await;
            let mut said = said.into_inner().unwrap();
            assert_eq!(done.is_err(), old_stays);
            if let Err(err) = done {
                said = err.to_string();
                assert!(said.contains("Choose Remove for this service"), "{said}");
            }
            assert!(said.contains("remove settling mark"), "{said}");
            // The next deploy does not begin while the mark is there.
            {
                let mut g = state.lock().unwrap();
                g.requests.clear();
                if !old_stays {
                    g.containers.clear();
                }
            }
            let err = deploy_gated(&engine, &direct_spec(1), open_gate()).await;
            err.unwrap_err();
            for never in ["DELETE", "/stop", "/rename", "/containers/create"] {
                assert_eq!(requests_with(&state, never), 0, "{never}");
            }
        }
    }

    /// While a deploy is not finished, what is not known keeps its mark: what the container
    /// that was set aside is, or a container of another service under the name.
    #[tokio::test]
    async fn a_mark_stays_while_its_containers_are_not_known() {
        for case in ["no labels", "no service", "another service"] {
            let (engine, state, _handle, _dir) = update_mock().await;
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
            engine.settling.mark_made(SIA, true, "new-1").unwrap();
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            assert!(engine.settling.pending(SIA), "{case}");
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
            let (engine, state, _handle, dir) = update_mock().await;
            let seen = Arc::new(Mutex::new(None));
            {
                let (file, seen) = (dir.path().join(SIA), Arc::clone(&seen));
                let mut g = state.lock().unwrap();
                g.containers.get_mut(SIA).unwrap()["Status"] = json!(was);
                g.once = Some((
                    format!("/old-1{first}"),
                    Box::new(move |g| {
                        *seen.lock().unwrap() = std::fs::read_to_string(file).ok();
                        g.start_error = Some("port in use".into());
                        g.refuse_delete_once = Some("cid-0001".into());
                    }),
                ));
            }
            deploy_gated(&engine, &direct_spec(1), open_gate())
                .await
                .unwrap_err();
            let content = if was == "running" { "" } else { "stopped" };
            assert_eq!(seen.lock().unwrap().as_deref(), Some(content), "{was}");
            let ran = was == "running";
            assert_eq!(
                engine.settling.unfinished(SIA),
                Unfinished::Deploy {
                    ran,
                    made: Some("cid-0001".to_owned())
                },
                "{was}"
            );

            state.lock().unwrap().start_error = None;
            let session = engine.open_engine_session().await.unwrap();
            let mark = engine.settling.unfinished(SIA);
            let (note, kept) = recover_set_aside(&session, SIA, mark, open_gate())
                .await
                .unwrap();
            assert_only_the_old_one(&state, after);
            assert_eq!(note.contains("It is stopped, as it was"), was == "exited");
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
        }
        let session = engine.open_engine_session().await.unwrap();
        let listed = api::list_managed_containers(&session).await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|c| c.container_id.as_str()).collect();
        assert_eq!(ids, vec!["new-1"]);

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
            .plan_removal("sia-hostd", 1, None, cancel.clone())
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
            json!({"env_key": "HOSTD_WALLET_SEED", "path": "/data/hostd.yml", "key": "recoveryPhrase", "words": 12})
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
        engine
            .deploy(&held, &spec, open_gate(), &|_| {}, CancellationToken::new())
            .await
            .unwrap();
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

    const SIA: &str = "cashpilot-sia-hostd";
    /// The stop of a container that nothing starts by itself.
    const QUIET: StopNote<'static> = StopNote {
        gated: false,
        mark_stopped: &|_, _| Err("nobody asked".to_owned()),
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
                spec.expect_image = Some("sha256:localdigest".into());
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
            let mut old = g.containers.remove(SIA).unwrap();
            old["Name"] = json!(format!("/{SIA}-replaced"));
            old["Status"] = json!("exited");
            g.containers.insert(format!("{SIA}-replaced"), old);
            g.containers.insert(
                SIA.to_owned(),
                desktop_container("new-1", SIA, "sha256:new", "running"),
            );
            g.refuse_from = Some(("/old-1/rename".into(), direct.clone()));
        }
        engine.settling.mark_made(SIA, true, "new-1").unwrap();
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
        assert!(
            said.contains("It is kept stopped: not from this IP"),
            "{said}"
        );
        // The deploy ends for a reason of its own. Why the service is down is said too.
        assert!(err.contains("no space"), "{err}");
        assert!(
            err.contains("It is kept stopped: not from this IP"),
            "{err}"
        );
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
            fence_network: Some(FenceNetwork { id: NET, fence }),
            ..direct.gate()
        }
    }

    /// Put the container `old-1` on the fence's network, as Docker shows it, or on more.
    fn attach_old(g: &mut MockDaemonState, networks: Value) {
        let c = g.containers.get_mut(SIA).unwrap();
        c["HostConfig"] = json!({"NetworkMode": FENCE_NETWORK});
        c["Networks"] = networks;
    }

    async fn by_hand(
        engine: &DockerEngine,
        what: &str,
        instance: u32,
        gate: StartGate<'_>,
    ) -> Result<(), ContainerError> {
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let cancel = CancellationToken::new();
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

    /// A gated container is created for the filtered network by its ID, so its first start
    /// needs no look. Without that ID nothing is touched.
    #[tokio::test]
    async fn a_gated_container_is_created_for_the_filtered_network() {
        let (engine, state, direct, _dir) = direct_mock("exited").await;
        let mut spec = direct_spec(1);
        spec.network = Some(FENCE_NETWORK.to_owned());
        spec.labels
            .insert(LABEL_FENCE_GATED.to_owned(), "true".to_owned());
        for id in [None, Some("")] {
            let fence = filter(id);
            let gate = StartGate {
                fence_network: id.map(|id| FenceNetwork {
                    id,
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
        assert_eq!(looks.count(), 0);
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
                let gate = StartGate {
                    fence_network: filtered.map(|id| FenceNetwork {
                        id,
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
                    assert_eq!(
                        err.to_string().contains("kept stopped: it runs only"),
                        !starts,
                        "{case}: {err}"
                    );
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
                    usize::from(*starts),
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
            let done = by_hand(&engine, "start", 1, on_filtered(&direct, &fence)).await;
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
            ("rollback", "/containers/create"),
        ] {
            let (engine, state, direct, _dir) = direct_mock("running").await;
            let fence = filter(Some(NET));
            {
                let lost = Arc::clone(&fence);
                let mut g = state.lock().unwrap();
                attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
                if what == "rollback" {
                    g.create_error = Some("no".into());
                }
                g.once = Some((
                    during.into(),
                    Box::new(move |_| lost.set_status(FenceStatus::default())),
                ));
            }
            let gate = on_filtered(&direct, &fence);
            let done = match what {
                "deploy" | "rollback" => deploy_gated(&engine, &gated_spec(), gate).await.map(drop),
                _ => by_hand(&engine, what, 1, gate).await,
            };
            let err = done.unwrap_err().to_string();
            assert!(err.contains("is not filtered now"), "{what}: {err}");
            assert_eq!(requests_with(&state, "/start"), 0, "{what}");
            assert_eq!(requests_with(&state, "/restart"), 0, "{what}");
        }
    }

    /// Docker can attach the old container to another network of the same name while it has
    /// its other name. A look from before the rename back does not count.
    #[tokio::test]
    async fn a_gated_container_is_looked_at_again_after_its_rename() {
        let (engine, state, direct, _dir) = direct_mock("running").await;
        {
            let mut g = state.lock().unwrap();
            attach_old(&mut g, json!({ FENCE_NETWORK: { "NetworkID": NET } }));
            g.create_error = Some("no".into());
            g.once = Some((
                "/containers/create".into(),
                Box::new(|g| {
                    g.once = Some((
                        "/old-1/rename".into(),
                        Box::new(|g| {
                            let c = g.containers.values_mut().next().unwrap();
                            c["Networks"] = json!({ FENCE_NETWORK: { "NetworkID": "other" } });
                        }),
                    ));
                }),
            ));
        }
        let fence = filter(Some(NET));
        let err = deploy_gated(&engine, &gated_spec(), on_filtered(&direct, &fence))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("kept stopped: it runs only"), "{err}");
        assert_only_the_old_one(&state, "exited");
        assert_eq!(requests_with(&state, "/start"), 0);
    }

    /// A new gated container needs no look on the connection that made it. On another one it
    /// does.
    #[tokio::test]
    async fn a_new_gated_container_is_looked_at_on_a_new_connection() {
        for moved in [false, true] {
            let (engine, state, direct, _dir) = direct_mock("exited").await;
            {
                let mut g = state.lock().unwrap();
                g.close_once = Some("/containers/create".into());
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
                    assert!(err.contains("it was replaced, try again"), "{err}");
                }
            }
        }
    }

    /// Only a gated container has a guard that must know of the user's stop. It knows before
    /// the stop, and hears otherwise when the container still runs. For any other one nobody is
    /// told, and a failed stop makes no further request.
    #[tokio::test]
    async fn a_stop_by_hand_is_noted_for_a_gated_container_only() {
        for (by_label, by_service, refused, status) in [
            (false, false, false, "running"),
            (false, false, true, "running"),
            (true, false, false, "running"),
            (false, true, false, "running"),
            (true, false, true, "running"),
            (true, false, true, "exited"),
        ] {
            let (engine, state, _, _dir) = direct_mock(status).await;
            {
                let mut g = state.lock().unwrap();
                if by_label {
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
                gated: by_service,
                mark_stopped: &mark_stopped,
                container: None,
            };
            let locker = SlugLocker::new();
            let (held, _g) = locker.try_lock("sia-hostd").unwrap();
            let cancel = CancellationToken::new();
            let done = engine.stop(&held, "sia-hostd", 1, 1, note, cancel).await;
            assert_eq!(done.is_err(), refused && status == "running", "{done:?}");
            let lines = state.lock().unwrap().requests.clone();
            let named = format!("/{SIA}/json");
            let looked = lines.iter().position(|l| l.ends_with(&named)).unwrap();
            let stop = "POST /v1.45/containers/old-1/stop".to_owned();
            let look = "GET /v1.45/containers/old-1/json".to_owned();
            let on = format!("NOTE {SIA} true");
            let off = format!("NOTE {SIA} false");
            let want = match (by_label || by_service, refused, status) {
                (false, ..) => vec![stop],
                (true, false, _) => vec![on, stop],
                (true, true, "running") => vec![on, stop, look, off],
                (true, true, _) => vec![on, stop, look],
            };
            assert_eq!(lines[looked + 1..], want);
        }
    }

    /// A stop that cannot be recorded does not happen, because the guard would undo it.
    #[tokio::test]
    async fn a_stop_by_hand_that_cannot_be_noted_does_not_happen() {
        let (engine, state, _, _dir) = direct_mock("running").await;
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
        let err = engine
            .stop(&held, "sia-hostd", 1, 1, note, cancel)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("could not record the stop of"), "{err}");
        assert_eq!(requests_with(&state, "/stop"), 0);
        assert_eq!(
            *told.lock().unwrap(),
            [true, false],
            "nothing is left noted"
        );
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
            let session = engine.open_engine_session().await.unwrap();
            let fence = filter(Some(NET));
            let gate = if gated {
                on_filtered(&direct, &fence)
            } else {
                direct.gate()
            };
            recover_set_aside(
                &session,
                SIA,
                Unfinished::Deploy {
                    ran: true,
                    made: None,
                },
                gate,
            )
            .await
            .unwrap();
            assert_only_the_old_one(&state, if gated { "exited" } else { "running" });
            session.close().await;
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
            assert!(text.contains("it was replaced, try again"), "{text}");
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
                text.contains("network net-old not found. Deploy it again"),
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
            err.contains("network net-1 not found. Deploy it again"),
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
                let (engine, state, direct, _dir) = direct_mock("exited").await;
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
        assert!(!err.contains("Deploy it again"), "{err}");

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
            assert!(err.to_string().contains("is not filtered now"), "{err}");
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

    /// The engine of the next start of the app, on the same data.
    fn later_start(engine: &DockerEngine, dir: &tempfile::TempDir) -> DockerEngine {
        let later = DockerEngine::with_endpoint(engine.endpoint.clone(), engine.env.clone());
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
            let again = c["HostConfig"]["RestartPolicy"]["Name"] == "unless-stopped"
                && c["HasBeenStarted"] == true
                && c["StoppedByHand"] != true;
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
            assert!(later.holds.is_untold("id-0"));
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
        assert!(engine.holds.is_untold("id-0"));
        settle(&engine, &state, &direct, true, false).await.unwrap();
        assert_eq!(requests_with(&state, &format!("NOTE {SIA} true")), 1);

        // The folder can be read, and says nothing of the note that it did not take.
        let (engine, _state, _, _dir) = hold_mock(&[]).await;
        let id = "no such folder/id-0";
        engine.holds.note_untold(id);
        assert!(!engine.holds.untold.pending(id));
        assert!(engine.holds.is_untold(id));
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

        let endpoint = hex::encode(Sha256::digest(engine.endpoint.given.as_bytes()));
        let folder = dir.path().join("stops").join(endpoint);
        std::fs::remove_dir(&folder).unwrap();
        std::fs::write(&folder, b"").unwrap();
        assert!(later.open_stops().is_err(), "it cannot be read");

        let unset = DockerEngine::with_endpoint(engine.endpoint.clone(), engine.env.clone());
        assert_eq!(unset.open_stops(), Ok(BTreeSet::new()), "no folder set");
    }

    /// The hold stopped it and could tell nobody. The user then stops it again, which cannot be
    /// recorded either and takes back its own word to the guard: the note of the hold stays.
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
        assert_eq!(*told.lock().unwrap(), [true, false]);
        let open = BTreeSet::from(["id-0".to_owned()]);
        assert_eq!(engine.open_stops(), Ok(open));
    }

    /// The user starts it by hand: that stop is over, and nobody is told of it any more.
    #[tokio::test]
    async fn a_start_by_hand_ends_the_note_of_a_stop() {
        for what in ["start", "restart"] {
            let (engine, state, direct, _dir) = hold_mock(&[(SIA, "running", "no")]).await;
            settle(&engine, &state, &direct, true, true).await.unwrap();
            assert!(engine.holds.is_untold("id-0"));
            direct.allow();
            by_hand(&engine, what, 1, direct.gate()).await.unwrap();
            assert!(!engine.holds.is_untold("id-0"), "{what}");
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
        assert_eq!(found.left, ["id-0 (Docker does not list it)"]);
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

        // Marks that cannot be read: every container may have one.
        let (engine, _state, _, dir) = hold_mock(&[(SIA, "exited", "no")]).await;
        let endpoint = hex::encode(Sha256::digest(engine.endpoint.given.as_bytes()));
        std::fs::write(dir.path().join(endpoint), b"").unwrap();
        let found = engine.direct_slugs(false, cancel).await.unwrap();
        assert_eq!(found.slugs.get("sia-hostd"), Some(&true));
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
        let endpoint = hex::encode(Sha256::digest(engine.endpoint.given.as_bytes()));
        let mark = dir.path().join(endpoint).join("id-0");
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

    /// The questions add no request to Docker.
    #[tokio::test]
    async fn an_allowed_action_makes_these_requests_and_no_more() {
        for (what, status, want) in PINNED {
            let (engine, state, direct, _dir) = direct_mock(status).await;
            let done = match what {
                "deploy" => deploy_gated(&engine, &direct_spec(1), direct.gate())
                    .await
                    .map(drop),
                "checked update" => {
                    let mut g = state.lock().unwrap();
                    g.image_id = Some("sha256:new".into());
                    drop(g);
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
                "POST /containers/cashpilot-sia-hostd/rename",
                "POST /containers/create",
                "POST /containers/cid-0001/start",
                "DELETE /containers/cashpilot-sia-hostd",
            ],
        ),
        (
            "start",
            "exited",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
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
            ],
        ),
        (
            "start, its network is gone",
            "exited",
            &[
                "GET /_ping",
                "GET /info",
                "GET /info",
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
                "POST /containers/cashpilot-sia-hostd/rename",
                "POST /containers/create",
                "POST /containers/cid-0001/start",
                "GET /containers/cid-0001/json",
                "DELETE /containers/cashpilot-sia-hostd",
                "DELETE /images/sha256%3Aold",
            ],
        ),
    ];
}
