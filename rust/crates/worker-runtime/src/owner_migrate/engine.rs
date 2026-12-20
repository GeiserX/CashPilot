//! [`Engine`] over the real Docker Engine API ([`DockerClient`]), with docker-py's semantics for
//! the calls `app/owner_migrate.py` makes: a container list returns each container's full inspect,
//! label filters go as lists, requests time out after 900 s (`timeout=900`), a stop waits for the
//! container's own timeout plus 10 s, and a container wait has no time limit.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::runtime::Runtime;

use super::{Engine, EngineError};
use crate::docker::{DockerClient, DockerError, MIGRATOR_STOP_TIMEOUT};

/// docker-py `DockerClient(timeout=900)`.
pub const MIGRATOR_TIMEOUT: Duration = Duration::from_secs(900);

pub struct DockerEngine {
    client: DockerClient,
    rt: Runtime,
    api_version: String,
}

fn engine_error(e: DockerError) -> EngineError {
    match e {
        DockerError::NotFound(_) => EngineError::NotFound(e.to_string()),
        other => EngineError::Other(other.to_string()),
    }
}

impl DockerEngine {
    /// Connect and ask the daemon for its API version at once, as docker-py's `version="auto"`
    /// does, so a socket that is not there fails here.
    pub fn connect(client: DockerClient) -> Result<Self, EngineError> {
        let client = client
            .with_timeout(MIGRATOR_TIMEOUT)
            .with_stop_timeout(MIGRATOR_STOP_TIMEOUT);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| EngineError::Other(format!("cannot start the Docker client: {e}")))?;
        let api_version = rt.block_on(client.api_version()).map_err(engine_error)?;
        Ok(Self {
            client,
            rt,
            api_version,
        })
    }

    fn run<T>(
        &self,
        fut: impl std::future::Future<Output = Result<T, DockerError>>,
    ) -> Result<T, EngineError> {
        self.rt.block_on(fut).map_err(engine_error)
    }
}

/// docker-py `utils.convert_filters`: a single value becomes a one-item list.
fn filters_or_none(filters: &Value) -> Option<Value> {
    let map = filters.as_object().filter(|m| !m.is_empty())?;
    Some(Value::Object(
        map.iter()
            .map(|(k, v)| {
                let v = match v {
                    Value::Array(_) => v.clone(),
                    Value::Bool(b) => json!([if *b { "true" } else { "false" }]),
                    other => json!([other]),
                };
                (k.clone(), v)
            })
            .collect(),
    ))
}

impl Engine for DockerEngine {
    fn api_version(&self) -> String {
        self.api_version.clone()
    }

    fn containers(&self, all: bool, filters: &Value) -> Result<Vec<Value>, EngineError> {
        let filters = filters_or_none(filters);
        let listed = self.run(
            self.client
                .list_containers_with_filters(all, filters.as_ref()),
        )?;
        // docker-py `containers.list(sparse=False)`: each one inspected; one removed in between
        // raises NotFound, as there.
        let mut out = Vec::with_capacity(listed.len());
        for summary in listed {
            let id = summary.get("Id").and_then(Value::as_str).unwrap_or("");
            out.push(self.run(self.client.inspect_container(id))?);
        }
        Ok(out)
    }

    fn container(&self, reference: &str) -> Result<Value, EngineError> {
        self.run(self.client.inspect_container(reference))
    }

    fn stop(&self, id: &str) -> Result<(), EngineError> {
        self.run(self.client.stop_container(id, None))
    }

    fn start(&self, id: &str) -> Result<(), EngineError> {
        self.run(self.client.start_container(id))
    }

    fn remove_container(&self, id: &str) -> Result<(), EngineError> {
        self.run(self.client.remove_or_not_found("containers", id, true))
    }

    fn create_container(&self, name: &str, body: &Value) -> Result<String, EngineError> {
        self.run(self.client.create_container(name, body))
    }

    fn wait(&self, id: &str) -> Result<Value, EngineError> {
        self.run(self.client.wait_container(id))
    }

    fn logs(&self, id: &str) -> Result<Vec<u8>, EngineError> {
        self.run(self.client.container_logs(id))
    }

    fn volumes(&self, labels: &[String]) -> Result<Vec<Value>, EngineError> {
        self.run(
            self.client
                .list_volumes_with_filters(&json!({"label": labels})),
        )
    }

    fn volume(&self, name: &str) -> Result<Value, EngineError> {
        self.run(self.client.inspect_volume(name))
    }

    fn create_volume(&self, name: &str, labels: &Value) -> Result<(), EngineError> {
        self.run(self.client.create_volume(name, labels))
            .map(|_| ())
    }

    fn remove_volume(&self, name: &str) -> Result<(), EngineError> {
        self.run(self.client.remove_or_not_found("volumes", name, false))
    }

    fn networks(&self, label: &str) -> Result<Vec<Value>, EngineError> {
        self.run(
            self.client
                .list_networks_with_filters(&json!({"label": [label]})),
        )
    }

    fn network(&self, reference: &str) -> Result<Value, EngineError> {
        self.run(self.client.inspect_network(reference))
    }

    fn create_network(&self, body: &Value) -> Result<String, EngineError> {
        self.run(self.client.create_network(body))
    }

    fn remove_network(&self, id: &str) -> Result<(), EngineError> {
        self.run(self.client.remove_or_not_found("networks", id, false))
    }

    fn connect(&self, network: &str, container: &str, endpoint: &Value) -> Result<(), EngineError> {
        self.run(self.client.connect_network(network, container, endpoint))
    }

    fn disconnect(&self, network: &str, container: &str) -> Result<(), EngineError> {
        self.run(self.client.disconnect_network(network, container, true))
    }

    fn image_id(&self, reference: &str) -> Result<String, EngineError> {
        self.run(self.client.inspect_image_id(reference))
    }
}
