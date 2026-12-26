//! The Docker of the LAN fence, on the engine that the user has.

use cashpilot_desktop_app::{
    BoxFuture, ContainerError, DesktopApp, FenceNetwork, FilteredNetwork, RouteError, Settled,
    StartGate,
};
use cashpilot_desktop_fence::docker::{
    DESKTOP_RUNTIME, DirectStart, Docker, DockerError, Inspect, LABEL_FENCE_GATED, LABEL_MANAGED,
    LABEL_RUNTIME, Labels, Summary,
};
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::deploy_rules::network_for_start;
use cashpilot_docker_engine::DockerEngine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

/// Before the start of the app is over, and after its end, each call is an error, so nothing in
/// Docker is changed by settings that nobody read.
#[derive(Clone)]
pub(crate) struct LiveDocker {
    pub app: Weak<DesktopApp>,
    pub engine: DockerEngine,
    pub catalog: Arc<DesktopCatalogProvider>,
}

pub(crate) fn docker_error(e: ContainerError) -> DockerError {
    match e {
        ContainerError::NotFound(why) => DockerError::NotFound(why),
        e => DockerError::Other(e.to_string()),
    }
}

impl LiveDocker {
    pub fn app(&self) -> Result<Arc<DesktopApp>, String> {
        let app = self.app.upgrade().ok_or("the app has ended")?;
        app.ready()?;
        Ok(app)
    }

    fn ready(&self) -> Result<Arc<DesktopApp>, DockerError> {
        self.app().map_err(DockerError::Other)
    }

    /// The catalog marks `slug` as a service that runs only behind the LAN fence.
    pub fn is_gated(&self, slug: &str) -> bool {
        let service = self.catalog.get(slug);
        service.is_some_and(|s| s.docker.fence_gated)
    }

    /// The filtered network that the container `name` of `slug` has to start on, `None` when it runs
    /// also without the filter. The fence is asked now, so the caller holds the service from
    /// before this to the end of the start: until then no check takes the filter away.
    pub async fn network_for_start(
        &self,
        slug: &str,
        name: &str,
        labels: &Labels,
    ) -> Result<Option<FilteredNetwork>, String> {
        let app = self.app()?;
        let marked = labels.get(LABEL_FENCE_GATED).is_some_and(|v| v == "true");
        if !marked && !self.is_gated(slug) {
            return Ok(None);
        }
        let fence = app.engines().lan_fence.as_ref();
        let net = network_for_start(fence, name, app.cancellation_token());
        net.await.map(Some)
    }

    /// Do one change of a container or a network to its end, also when nobody waits for it any
    /// more, as when the app closes. The shutdown waits for it.
    pub async fn change<T, F>(
        &self,
        change: impl FnOnce(DockerEngine) -> F,
    ) -> Result<T, ContainerError>
    where
        F: Future<Output = Result<T, ContainerError>> + Send + 'static,
        T: Send + 'static,
    {
        let app = self.app().map_err(ContainerError::Unavailable)?;
        let work = app.running().begin();
        let work = work.map_err(ContainerError::Unavailable)?;
        let change = change(self.engine.clone());
        let done = tokio::spawn(async move {
            let _work = work;
            change.await
        });
        done.await
            .unwrap_or_else(|e| Err(ContainerError::Failed(e.to_string())))
    }

    /// The containers that match `filters`.
    pub async fn list(&self, filters: Value) -> Result<Vec<Value>, DockerError> {
        self.ready()?;
        self.engine.containers(&filters).await.map_err(docker_error)
    }
}

/// The labels of a container that this app made.
pub(crate) fn ours() -> Vec<String> {
    vec![
        format!("{LABEL_MANAGED}=true"),
        format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME}"),
    ]
}

/// Docker writes `null` for what is empty, and Podman leaves parts out.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Listed {
    id: String,
    names: Option<Vec<String>>,
    labels: Option<Labels>,
    state: String,
    host_config: Option<ListedHost>,
    network_settings: Option<ListedNetworks>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ListedHost {
    network_mode: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ListedNetworks {
    networks: Option<BTreeMap<String, Option<ListedEndpoint>>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListedEndpoint {
    #[serde(rename = "NetworkID")]
    network: Option<String>,
}

/// One that cannot be read is an error for the whole list: without it, nobody knows what runs.
pub(crate) fn summaries(all: Vec<Value>) -> Result<Vec<Summary>, String> {
    let one = |v: Value| {
        let c: Listed = serde_json::from_value(v)
            .map_err(|e| format!("Docker listed a container that cannot be read: {e}"))?;
        if c.id.is_empty() {
            return Err("Docker listed a container without an ID".to_owned());
        }
        let networks = c.network_settings.and_then(|n| n.networks);
        let id = |e: Option<ListedEndpoint>| e.and_then(|e| e.network).unwrap_or_default();
        Ok(Summary {
            id: c.id,
            names: c.names.unwrap_or_default(),
            labels: c.labels.unwrap_or_default(),
            state: c.state,
            network_mode: c
                .host_config
                .and_then(|h| h.network_mode)
                .unwrap_or_default(),
            networks: networks
                .unwrap_or_default()
                .into_iter()
                .map(|(name, e)| (name, id(e)))
                .collect(),
        })
    };
    all.into_iter().map(one).collect()
}

fn inspected(c: &Value) -> Inspect {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let state = &c["State"];
    let host = &c["HostConfig"];
    let labels = c["Config"].is_object().then(|| {
        let labels = c["Config"]["Labels"].as_object();
        let pairs = labels.into_iter().flatten();
        pairs
            .filter_map(|(k, v)| Some((k.clone(), text(v)?)))
            .collect()
    });
    let networks = c["NetworkSettings"].is_object().then(|| {
        let all = c["NetworkSettings"]["Networks"].as_object();
        all.into_iter().flatten().map(|(k, _)| k.clone()).collect()
    });
    Inspect {
        id: text(&c["Id"]).unwrap_or_default(),
        name: text(&c["Name"]).unwrap_or_default(),
        labels,
        state: text(&state["Status"]),
        started_at: text(&state["StartedAt"]).unwrap_or_default(),
        state_error: text(&state["Error"]).unwrap_or_default(),
        network_mode: text(&host["NetworkMode"]),
        restart_policy: host
            .is_object()
            .then(|| text(&host["RestartPolicy"]["Name"]).unwrap_or_default()),
        networks,
    }
}

impl DirectStart for LiveDocker {
    fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError> {
        match self.app() {
            Ok(app) => app.direct_start_allowed(slug, leaving),
            Err(message) => Err(RouteError {
                code: "setting_unknown",
                message,
            }),
        }
    }
}

impl Docker for LiveDocker {
    fn list_desktop(&self, exited_only: bool) -> BoxFuture<'_, Result<Vec<Summary>, DockerError>> {
        Box::pin(async move {
            let mut filters = json!({ "label": ours() });
            if exited_only {
                filters["status"] = json!(["exited"]);
            }
            summaries(self.list(filters).await?).map_err(DockerError::Other)
        })
    }

    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspect, DockerError>> {
        Box::pin(async move {
            self.ready()?;
            let c = self.engine.container(name).await.map_err(docker_error)?;
            Ok(inspected(&c))
        })
    }

    fn start<'a>(
        &'a self,
        settled: Settled<'a>,
        net: Option<&'a FilteredNetwork>,
    ) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            let app = self.ready()?;
            let fence = app.engines().lan_fence.as_ref();
            // The engine looks at the container itself: its network has to be this one.
            let gate = StartGate {
                direct: app.as_ref(),
                leaving: None,
                fence_network: net.map(|net| FenceNetwork { net, fence }),
                container: None,
            };
            let gated = self.is_gated(settled.slug());
            let started = self.engine.start_settled(settled, gate, gated).await;
            started.map_err(docker_error)
        })
    }

    fn disable_restart<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            let id = id.to_owned();
            let done = self.change(|engine| async move { engine.never_restart(&id).await });
            done.await.map_err(docker_error)
        })
    }

    fn open_stops(&self) -> Result<BTreeSet<String>, String> {
        self.engine.open_stops()
    }
}
