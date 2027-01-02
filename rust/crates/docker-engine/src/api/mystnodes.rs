//! A restored identity can only be used by one node. Ask on the engine that
//! has the volume and check again on the session that will start the node.
use super::*;
use cashpilot_desktop_runtime::handover::native_node::{
    native_mystnodes_stopped, restored_mystnodes_identity,
};

pub const VOLUME: &str = "mysterium-data";
pub const TARGET: &str = "/var/lib/mysterium-node";

fn unreadable() -> ContainerError {
    ContainerError::Failed(say("go.runtime.mystnodes.unreadable", &[]))
}

pub(super) fn conflict() -> ContainerError {
    ContainerError::Conflict(say("go.runtime.mystnodes.conflict", &[]))
}

#[derive(Deserialize)]
struct Local {
    #[serde(flatten)]
    container: ApiContainerSummary,
    #[serde(rename = "Mounts", deserialize_with = "null_is_empty")]
    mounts: Vec<ApiInspectMount>,
}

/// On the heap: every deploy of every service holds these checks, and its future lives on the
/// stack, where they do not fit any more.
type Boxed<F> = Pin<Box<F>>;

/// Only a missing connection allows the user to opt into a new native node.
/// A reply that failed the engine checks must still block both choices.
pub fn connect(
    engine: &crate::DockerEngine,
    cancel: &CancellationToken,
) -> Boxed<impl Future<Output = Result<Option<EngineSession>, ContainerError>>> {
    Box::pin(cancellable(cancel, async {
        let at = engine.place().map_err(|_| unreadable())?;
        let opened =
            EngineSession::open_until(&at.target, &at.api_version, &engine.env, &engine.closing)
                .await;
        match opened {
            Ok(session) => engine.wanted(session).await.map(Some),
            Err(SessionError::Transport(
                TransportError::Io(_)
                | TransportError::Timeout(_)
                | TransportError::Closed(_)
                | TransportError::ConnectionLost(_),
            )) => {
                if !native_mystnodes_stopped() {
                    return Err(conflict());
                }
                Ok(None)
            }
            Err(_) => Err(unreadable()),
        }
    }))
}

/// Before consent there is no pull, container creation or volume mount.
pub fn inspect(
    session: &EngineSession,
    image: &str,
    created: Option<&str>,
) -> Boxed<impl Future<Output = Result<Option<String>, ContainerError>>> {
    Box::pin(async move {
        let get = async |path: &str| {
            let r = session
                .request(Method::GET, path, None, None, DEFAULT_REQUEST_TIMEOUT)
                .await
                .map_err(|_| unreadable())?;
            Ok::<_, ContainerError>(r)
        };
        // A renamed container can use the same volume. A copy made from the
        // same backup can run the node under a different volume name too.
        let list = get("/containers/json?all=1").await?;
        if list.status != StatusCode::OK {
            return Err(unreadable());
        }
        let local: Vec<Local> = serde_json::from_slice(&list.body).map_err(|_| unreadable())?;
        let nodes = local.iter().filter(|item| {
            let c = &item.container;
            c.names
                .iter()
                .any(|n| n.trim_start_matches('/') == "cashpilot-mysterium")
                || c.labels
                    .get(LABEL_SERVICE)
                    .is_some_and(|s| s == "mysterium")
                || crate::drift::same_repository(&c.image, image)
                || item.mounts.iter().any(|m| m.name == VOLUME)
        });
        if nodes.map(|item| item.container.id.as_str()).ne(created) {
            return Err(ContainerError::Conflict(say(
                "go.runtime.mystnodes.container",
                &[],
            )));
        }
        if !native_mystnodes_stopped() {
            return Err(conflict());
        }
        let response = get(&format!("/volumes/{VOLUME}")).await?;
        if volume_gone(&response) {
            return Ok(None);
        }
        let volume: Value = serde_json::from_slice(&response.body).map_err(|_| unreadable())?;
        let engine = session.engine_ref();
        if response.status != StatusCode::OK
            || volume["Name"] != VOLUME
            || volume["CreatedAt"].as_str().is_none_or(str::is_empty)
            || engine.daemon_id.is_empty()
        {
            return Err(unreadable());
        }
        let identity = json!([
            engine.daemon_id,
            image,
            VOLUME,
            volume["CreatedAt"],
            volume["Driver"],
            volume["Mountpoint"]
        ]);
        Ok(Some(hex::encode(Sha256::digest(identity.to_string()))))
    })
}

pub(super) fn check(
    session: &EngineSession,
    spec: &DeploySpec,
    expected: &str,
    made: Option<&ApiInspectResponse>,
) -> Boxed<impl Future<Output = Result<(), ContainerError>>> {
    Box::pin(async move {
        let id = made.map(|c| c.id.as_str());
        if inspect(session, &spec.image, id).await?.as_deref() != Some(expected) {
            return Err(conflict());
        }
        let Some(c) = made else { return Ok(()) };
        if c.config.image != spec.image
            || c.state.running != Some(false)
            || !c
                .mounts
                .iter()
                .any(|m| m.kind == "volume" && m.name == VOLUME && m.destination == TARGET && m.rw)
        {
            return Err(conflict());
        }
        // Read only the keystore through the stopped container. A missing, empty
        // or damaged store must not let the node silently generate a new identity.
        let path = format!(
            "/containers/{}/archive?path={}",
            encode_seg(&c.id),
            encode_seg(&format!("{TARGET}/keystore"))
        );
        let archive = session
            .request_bounded(Method::GET, &path, DEFAULT_REQUEST_TIMEOUT, 4 * 1024 * 1024)
            .await
            .map_err(|_| unreadable())?;
        if archive.status != StatusCode::OK || restored_mystnodes_identity(&archive.body).is_none()
        {
            return Err(unreadable());
        }
        Ok(())
    })
}
