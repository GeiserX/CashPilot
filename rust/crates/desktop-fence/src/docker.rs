//! The Docker calls the fence rows make, as a seam (Go uses the moby client
//! directly). The B19a `ContainerRuntime` has no inspect-by-name, rename or
//! network calls, so the rows here take this trait; the engine adapter belongs to
//! the lane that builds the Docker engine crate. Labels, names and ownership checks
//! are Go's (runtime.go, copies.go, desktop_containers.go, proxied.go).

pub use cashpilot_desktop_app::DirectStart;
use cashpilot_desktop_app::{
    BoxFuture, FilteredNetwork, HeldSlug, Listed, OpenDeploys, Settled, StartedBy, listed_name,
};
use cashpilot_desktop_native::i18n::ts;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Go runtime.go:38-41.
pub const LABEL_MANAGED: &str = "cashpilot.managed";
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_VERSION: &str = "cashpilot.version";
pub const LABEL_RUNTIME: &str = "cashpilot.runtime";
/// Go copies.go:29.
pub const LABEL_INSTANCE: &str = "cashpilot.instance";
/// Go proxied.go:74-90.
pub const LABEL_PROXY: &str = "cashpilot.proxy";
pub const LABEL_ROLE: &str = "cashpilot.role";
/// Go runtime.go:1595.
pub const LABEL_FENCE_GATED: &str = "cashpilot.fence-gated";
/// Go desktop_containers.go:21.
pub const DESKTOP_RUNTIME: &str = "existing-docker";
/// Go lanfence.go:78.
pub const FENCE_NETWORK: &str = "cashpilot-isolated";

pub type Labels = BTreeMap<String, String>;

/// A Docker error. `NotFound` is Go `cerrdefs.IsNotFound`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerError {
    NotFound(String),
    Other(String),
}

impl fmt::Display for DockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DockerError {}

/// Go `context.DeadlineExceeded` as the moby client reports it.
pub const DEADLINE_EXCEEDED: &str = "context deadline exceeded";

/// The parts of `container.InspectResponse` the fence rows read. `None` is Go's nil
/// pointer (Config, State, HostConfig, NetworkSettings).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inspect {
    pub id: String,
    pub name: String,
    pub labels: Option<Labels>,
    pub state: Option<String>,
    /// `State.StartedAt` as Docker writes it; empty when it sent none.
    pub started_at: String,
    /// `State.Error`, Docker's reason a start failed.
    pub state_error: String,
    pub network_mode: Option<String>,
    /// `HostConfig.RestartPolicy.Name`; `None` when HostConfig is nil.
    pub restart_policy: Option<String>,
    pub networks: Option<Vec<String>>,
}

/// The parts of `container.Summary` the fence rows read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub id: String,
    pub names: Vec<String>,
    pub labels: Labels,
    pub state: String,
    /// `HostConfig.NetworkMode`.
    pub network_mode: String,
    /// `NetworkSettings.Networks`: endpoint network name to its `NetworkID`.
    pub networks: BTreeMap<String, String>,
}

/// The Docker calls of the fence rows.
pub trait Docker: DirectStart {
    /// `ContainerList(All, label=cashpilot.managed=true, label=cashpilot.runtime=existing-docker)`,
    /// with `status=exited` too when `exited_only`.
    fn list_desktop(&self, exited_only: bool) -> BoxFuture<'_, Result<Vec<Summary>, DockerError>>;
    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspect, DockerError>>;
    /// Start the container that `settled` is about.
    ///
    /// ```
    /// use cashpilot_desktop_app::Settled;
    /// use cashpilot_desktop_fence::docker::Docker;
    ///
    /// async fn start(docker: &dyn Docker, settled: Settled<'_>) -> bool {
    ///     docker.start(settled, None).await.is_ok()
    /// }
    /// ```
    ///
    /// Nobody starts one by its ID alone:
    ///
    /// ```compile_fail,E0308
    /// use cashpilot_desktop_fence::docker::Docker;
    ///
    /// async fn start(docker: &dyn Docker) -> bool {
    ///     docker.start("id-1", None).await.is_ok()
    /// }
    /// ```
    ///
    /// `net` is the network that the fence just gave for this start. A container that runs only
    /// behind the filter does not start without it.
    fn start<'a>(
        &'a self,
        settled: Settled<'a>,
        net: Option<&'a FilteredNetwork>,
    ) -> BoxFuture<'a, Result<(), DockerError>>;
    /// `ContainerUpdate(id, RestartPolicy{Name: "no"})`.
    fn disable_restart<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), DockerError>>;
    /// The IDs of the containers that were stopped on purpose while the guard could not be told,
    /// also in an earlier run of the app. Read anew at each call, because the answer is for the
    /// start that follows. An error: any container may be one, so none is started.
    fn open_stops(&self) -> Result<BTreeSet<String>, String>;
}

/// The containers of a list, for [`Settled::of`].
pub(crate) fn listed(all: &[Summary]) -> impl Iterator<Item = Listed<'_>> + Clone {
    all.iter().map(|c| {
        let name = listed_name(&c.names);
        (c.id.as_str(), name, &c.labels)
    })
}

/// The proof that the container `id` of the service that `held` has the lock of may be started,
/// by the app itself, from a new list. An error: why it may not.
pub async fn settled<'h, D: Docker + ?Sized>(
    docker: &D,
    settling: &OpenDeploys,
    held: &'h HeldSlug,
    id: &str,
) -> Result<Settled<'h>, String> {
    let all = docker.list_desktop(false).await;
    let all = all.map_err(|e| e.to_string())?;
    Settled::of(held, id, listed(&all), settling, StartedBy::App)
}

/// Go `containerName`.
pub fn container_name(slug: &str) -> String {
    format!("cashpilot-{slug}")
}

/// Go `copyName` (copies.go:49-54).
pub fn copy_name(slug: &str, n: i64) -> String {
    if n <= 1 {
        container_name(slug)
    } else {
        format!("{}-{n}", container_name(slug))
    }
}

/// Go `instanceOf` (copies.go:57-63).
pub fn instance_of(labels: &Labels) -> i64 {
    match labels
        .get(LABEL_INSTANCE)
        .and_then(|v| v.parse::<i64>().ok())
    {
        Some(n) if n >= 1 => n,
        _ => 1,
    }
}

fn label<'a>(labels: &'a Labels, key: &str) -> &'a str {
    labels.get(key).map_or("", String::as_str)
}

/// Go `IsDesktopContainer` (desktop_containers.go:25-27).
pub fn is_desktop_container(labels: &Labels) -> bool {
    label(labels, LABEL_MANAGED) == "true" && label(labels, LABEL_RUNTIME) == DESKTOP_RUNTIME
}

/// Go `IsProxied` (proxied.go:261-263).
pub fn is_proxied(labels: &Labels) -> bool {
    !label(labels, LABEL_PROXY).is_empty() || !label(labels, LABEL_ROLE).is_empty()
}

/// Go `firstName` (lanfence.go:1242-1247), by [`listed_name`]: the own name of the container.
pub fn first_name(names: &[String]) -> String {
    match listed_name(names) {
        "" => ts("go.runtime.fence.unnamedEarner", &[]),
        name => name.to_owned(),
    }
}

/// Go `strconv.Quote` for the ASCII names Docker uses.
pub fn go_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

#[cfg(any(test, feature = "fakes"))]
pub mod fake {
    //! A Docker that keeps containers in memory and records each call as Go's
    //! harness names it (`GET /containers/{name}/json`, ...).

    use super::*;
    use cashpilot_desktop_app::RouteError;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, Default)]
    pub struct Container {
        pub id: String,
        pub name: String,
        pub labels: Labels,
        pub state: String,
        pub started_at: String,
        pub state_error: String,
        pub restart_policy: String,
        pub network_mode: String,
        pub networks: Vec<String>,
        /// Network IDs that are not `{name}-id`.
        pub network_ids: BTreeMap<String, String>,
        /// Names that links of other containers give it. The list has them first.
        pub links: Vec<String>,
    }

    type Hook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
    pub type EachCall = Arc<dyn Fn(&str, usize) -> BoxFuture<'static, ()> + Send + Sync>;

    #[derive(Default, Clone)]
    pub struct FakeDocker {
        pub containers: Arc<Mutex<Vec<Container>>>,
        pub calls: Arc<Mutex<Vec<String>>>,
        pub fail: Arc<Mutex<BTreeMap<String, String>>>,
        /// Why no service may run from this computer's own IP.
        pub no_direct: Arc<Mutex<Option<String>>>,
        /// A service that has a route through a proxy.
        pub routed: Arc<Mutex<Option<&'static str>>>,
        /// The answer of `open_stops`, unless the call `open stops` fails.
        pub open_stops: Arc<Mutex<BTreeSet<String>>>,
        hooks: Arc<Mutex<BTreeMap<String, Hook>>>,
        /// Runs before each call, with the call and how many there were before it.
        pub each_call: Arc<Mutex<Option<EachCall>>>,
    }

    impl FakeDocker {
        pub fn add(&self, c: Container) {
            self.containers.lock().unwrap().push(c);
        }
        pub fn container(&self, name: &str) -> Option<Container> {
            self.containers
                .lock()
                .unwrap()
                .iter()
                .find(|c| c.name == name)
                .cloned()
        }
        /// How many starts were asked of Docker, refused ones too.
        pub fn starts(&self) -> usize {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|c| c.ends_with("/start")).count()
        }
        pub fn set_state(&self, id: &str, state: &str) {
            for c in self.containers.lock().unwrap().iter_mut() {
                if c.id == id {
                    c.state = state.to_owned();
                }
            }
        }
        pub fn names(&self) -> Vec<String> {
            self.containers
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.name.clone())
                .collect()
        }
        /// Runs `hook` before the call named `call` answers (Go harness `BeforeCall`).
        pub fn before_call(
            &self,
            call: &str,
            hook: impl Fn() -> BoxFuture<'static, ()> + Send + Sync + 'static,
        ) {
            self.hooks
                .lock()
                .unwrap()
                .insert(call.to_owned(), Arc::new(hook));
        }
        /// Makes the call named `call` fail with `message`.
        pub fn fail_call(&self, call: &str, message: &str) {
            self.fail
                .lock()
                .unwrap()
                .insert(call.to_owned(), message.to_owned());
        }
        async fn enter(&self, call: String) -> Result<(), DockerError> {
            let before = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(call.clone());
                calls.len() - 1
            };
            let each = self.each_call.lock().unwrap().clone();
            if let Some(h) = each {
                h(&call, before).await;
            }
            let hook = self.hooks.lock().unwrap().get(&call).cloned();
            if let Some(h) = hook {
                h().await;
            }
            match self.fail.lock().unwrap().get(&call) {
                Some(m) => Err(DockerError::Other(m.clone())),
                None => Ok(()),
            }
        }
        fn find(&self, key: &str) -> Option<Container> {
            self.containers
                .lock()
                .unwrap()
                .iter()
                .find(|c| c.id == key || c.name == key)
                .cloned()
        }
        fn summaries(&self, want: impl Fn(&Container) -> bool) -> Vec<Summary> {
            let all = self.containers.lock().unwrap();
            all.iter()
                .filter(|c| want(c))
                .map(|c| Summary {
                    id: c.id.clone(),
                    names: [c.links.clone(), vec![format!("/{}", c.name)]].concat(),
                    labels: c.labels.clone(),
                    state: c.state.clone(),
                    network_mode: c.network_mode.clone(),
                    networks: c
                        .networks
                        .iter()
                        .map(|n| {
                            let id = c.network_ids.get(n).cloned();
                            (n.clone(), id.unwrap_or_else(|| format!("{n}-id")))
                        })
                        .collect(),
                })
                .collect()
        }
        fn not_found(key: &str) -> DockerError {
            DockerError::NotFound(format!(
                "Error response from daemon: No such container: {key}"
            ))
        }
    }

    impl DirectStart for FakeDocker {
        fn direct_start_allowed(&self, slug: &str, _: Option<i64>) -> Result<(), RouteError> {
            let (code, message) = if let Some(why) = self.no_direct.lock().unwrap().clone() {
                ("proxied_only", why)
            } else if slug.is_empty() {
                ("route_unknown", "no service was named".to_owned())
            } else if *self.routed.lock().unwrap() == Some(slug) {
                ("route_locked", format!("{slug} runs through a proxy"))
            } else {
                return Ok(());
            };
            Err(RouteError { code, message })
        }
    }

    impl Docker for FakeDocker {
        fn open_stops(&self) -> Result<BTreeSet<String>, String> {
            match self.fail.lock().unwrap().get("open stops") {
                Some(why) => Err(why.clone()),
                None => Ok(self.open_stops.lock().unwrap().clone()),
            }
        }
        fn list_desktop(
            &self,
            exited_only: bool,
        ) -> BoxFuture<'_, Result<Vec<Summary>, DockerError>> {
            Box::pin(async move {
                self.enter("GET /containers/json".into()).await?;
                Ok(self.summaries(|c| {
                    is_desktop_container(&c.labels) && (!exited_only || c.state == "exited")
                }))
            })
        }
        fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspect, DockerError>> {
            Box::pin(async move {
                self.enter(format!("GET /containers/{name}/json")).await?;
                let c = self.find(name).ok_or_else(|| Self::not_found(name))?;
                Ok(Inspect {
                    id: c.id,
                    name: format!("/{}", c.name),
                    labels: Some(c.labels),
                    state: Some(c.state),
                    started_at: c.started_at,
                    state_error: c.state_error,
                    network_mode: Some(c.network_mode),
                    restart_policy: Some(c.restart_policy),
                    networks: Some(c.networks),
                })
            })
        }
        fn start<'a>(
            &'a self,
            settled: Settled<'a>,
            _: Option<&'a FilteredNetwork>,
        ) -> BoxFuture<'a, Result<(), DockerError>> {
            Box::pin(async move {
                let id = settled.spend();
                let id = id.map_err(|e| DockerError::Other(e.to_string()))?;
                let name = self.find(&id).map(|c| c.name).unwrap_or_else(|| id.clone());
                self.enter(format!("POST /containers/{name}/start")).await?;
                let mut all = self.containers.lock().unwrap();
                let c = all
                    .iter_mut()
                    .find(|c| c.id == id)
                    .ok_or_else(|| Self::not_found(&id))?;
                c.state = "running".into();
                // Each run has its own start time.
                c.started_at = format!("run-{}", self.calls.lock().unwrap().len());
                Ok(())
            })
        }
        fn disable_restart<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
            Box::pin(async move {
                let name = self
                    .find(id)
                    .map(|c| c.name)
                    .unwrap_or_else(|| id.to_owned());
                self.enter(format!("POST /containers/{name}/update"))
                    .await?;
                let mut all = self.containers.lock().unwrap();
                let c = all
                    .iter_mut()
                    .find(|c| c.id == id || c.name == id)
                    .ok_or_else(|| Self::not_found(id))?;
                c.restart_policy = "no".into();
                Ok(())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Labels {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn names_and_ownership_are_gos() {
        assert_eq!(copy_name("pawns", 1), "cashpilot-pawns");
        assert_eq!(copy_name("pawns", 3), "cashpilot-pawns-3");
        assert_eq!(instance_of(&labels(&[(LABEL_INSTANCE, "0")])), 1);
        assert_eq!(instance_of(&labels(&[(LABEL_INSTANCE, "2")])), 2);
        let desk = labels(&[(LABEL_MANAGED, "true"), (LABEL_RUNTIME, DESKTOP_RUNTIME)]);
        assert!(is_desktop_container(&desk));
        assert_eq!(first_name(&[]), "a fence-gated earner");
        let linked = ["/db/earner", "/cashpilot-pawns"].map(str::to_owned);
        assert_eq!(first_name(&linked), "cashpilot-pawns");
    }
}
