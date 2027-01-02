//! The requests to Docker that the tunnels need. No error text here is safe to show before
//! the logins are out of it.
use cashpilot_docker_engine::{EngineSession, HttpResponse, api};
use http::Method;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
const ANSWER: Duration = Duration::from_secs(15);
/// Seconds a tunnel or a gate gets to end. Longer than the 5 s `tunnel/cp-tunnel` gives
/// `tailscale logout`: one killed before it logged out leaves its device in the tailnet.
pub(crate) const TUNNEL_STOP: u32 = 10;

pub(crate) async fn send(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<HttpResponse, String> {
    send_within(session, method, path, body, ANSWER).await
}

async fn send_within(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
    limit: Duration,
) -> Result<HttpResponse, String> {
    let mime = if method == Method::PUT {
        "application/x-tar"
    } else {
        "application/json"
    };
    session
        .request(method, path, body.map(Into::into), Some(mime), limit)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) fn refused(answer: &HttpResponse) -> String {
    format!("Docker HTTP {}", answer.status.as_u16())
}

pub(crate) async fn request(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let answer = send(session, method, path, body).await?;
    if !answer.status.is_success() {
        return Err(refused(&answer));
    }
    Ok(answer.body.to_vec())
}

/// `cat path` inside container `id`, through an exec. The ready file is on a
/// tmpfs, which Docker's archive endpoint does not see. The answer ends with its
/// connection, so the next request goes on over a new checked one.
pub(crate) async fn read_file(
    session: &EngineSession,
    id: &str,
    path: &str,
) -> Result<String, String> {
    let exec = json!({"AttachStdout":true,"AttachStderr":true,"Cmd":["cat",path]});
    let made = request(
        session,
        Method::POST,
        &format!("/containers/{id}/exec"),
        Some(exec.to_string().into_bytes()),
    )
    .await?;
    let made: Value = serde_json::from_slice(&made).map_err(|e| e.to_string())?;
    let exec_id = hex_id(&made).ok_or("invalid Docker exec ID")?;
    let raw = request(
        session,
        Method::POST,
        &format!("/exec/{exec_id}/start"),
        Some(json!({"Detach":false,"Tty":false}).to_string().into_bytes()),
    )
    .await?;
    Ok(api::demux_docker_logs(&raw))
}

/// Do this to its end, also when the caller stops waiting for it.
pub(crate) async fn to_its_end<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    tokio::spawn(work).await.ok()
}

pub(crate) fn hex_id(answer: &Value) -> Option<&str> {
    answer["Id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The container with this name or ID, or none when Docker has none.
pub(crate) async fn inspect(session: &EngineSession, id: &str) -> Result<Option<Value>, String> {
    let answer = send(
        session,
        Method::GET,
        &format!("/containers/{id}/json"),
        None,
    )
    .await?;
    if answer.status.as_u16() == 404 {
        return Ok(None);
    }
    if !answer.status.is_success() {
        return Err(refused(&answer));
    }
    let found = serde_json::from_slice(&answer.body).map_err(|e| e.to_string())?;
    Ok(Some(found))
}

/// Why nothing answers to a create.
#[derive(Debug)]
pub(crate) enum NotMade {
    /// Docker said no, so there is nothing.
    Refused(String),
    /// It may exist, or still come.
    Unknown(String),
}
impl NotMade {
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Refused(e) | Self::Unknown(e) => e,
        }
    }
}

pub(crate) async fn create(
    session: &EngineSession,
    name: &str,
    body: &Value,
) -> Result<String, NotMade> {
    let path = format!("/containers/create?name={name}");
    let made = send(
        session,
        Method::POST,
        &path,
        Some(body.to_string().into_bytes()),
    )
    .await
    .map_err(NotMade::Unknown)?;
    if made.status.is_client_error() {
        return Err(NotMade::Refused(refused(&made)));
    }
    if !made.status.is_success() {
        return Err(NotMade::Unknown(refused(&made)));
    }
    let data: Value =
        serde_json::from_slice(&made.body).map_err(|e| NotMade::Unknown(e.to_string()))?;
    hex_id(&data)
        .map(str::to_owned)
        .ok_or_else(|| NotMade::Unknown("invalid Docker container ID".into()))
}

/// Hand files into the secret folder of a container.
pub(crate) async fn hand(session: &EngineSession, id: &str, tar: Vec<u8>) -> Result<(), String> {
    let path = format!(
        "/containers/{id}/archive?path={}",
        super::tunnel::SECRET_DIR
    );
    request(session, Method::PUT, &path, Some(tar))
        .await
        .map(drop)
}

pub(crate) async fn start(session: &EngineSession, id: &str) -> Result<(), String> {
    let path = format!("/containers/{id}/start");
    let answer = send(session, Method::POST, &path, None).await?;
    done(&answer)
}

/// Whether what was asked for is so now: 304 says that it was before.
fn done(answer: &HttpResponse) -> Result<(), String> {
    if answer.status.is_success() || answer.status.as_u16() == 304 {
        return Ok(());
    }
    Err(refused(answer))
}

/// Stop a container, which gets `secs` to end by itself. One that is gone is stopped.
pub(crate) async fn stop(session: &EngineSession, id: &str, secs: u32) -> Result<(), String> {
    let path = format!("/containers/{id}/stop?t={secs}");
    let limit = ANSWER + Duration::from_secs(secs.into());
    let answer = send_within(session, Method::POST, &path, None, limit).await?;
    if answer.status.as_u16() == 404 {
        return Ok(());
    }
    done(&answer)
}

/// Remove container `id`, with its anonymous volumes if `volumes`. A tunnel's holds the login.
pub(crate) async fn delete(session: &EngineSession, id: &str, volumes: bool) -> Result<(), String> {
    let path = format!("/containers/{id}?force=1&v={}", u8::from(volumes));
    let answer = send(session, Method::DELETE, &path, None).await?;
    if answer.status.is_success() || answer.status.as_u16() == 404 {
        return Ok(());
    }
    Err(refused(&answer))
}

/// Start a container again, which gets `secs` to end by itself.
pub(crate) async fn restart(session: &EngineSession, id: &str, secs: u32) -> Result<(), String> {
    let path = format!("/containers/{id}/restart?t={secs}");
    let limit = ANSWER + Duration::from_secs(secs.into());
    let answer = send_within(session, Method::POST, &path, None, limit).await?;
    done(&answer)
}

/// Docker does not start this one by itself any more. It goes on as it is.
pub(crate) async fn no_policy(session: &EngineSession, id: &str) -> Result<(), String> {
    let body = json!({"RestartPolicy":{"Name":"no","MaximumRetryCount":0}});
    let path = format!("/containers/{id}/update");
    let body = Some(body.to_string().into_bytes());
    request(session, Method::POST, &path, body).await.map(drop)
}

/// What a container has received and sent since it was started. An engine can answer without
/// having any.
pub(crate) async fn counters(
    session: &EngineSession,
    id: &str,
) -> Result<(Option<u64>, Option<u64>), String> {
    let path = format!("/containers/{id}/stats?stream=false&one-shot=true");
    let raw = request(session, Method::GET, &path, None).await?;
    let stats: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let nets = stats["networks"].as_object();
    let nets = nets.into_iter().flatten().filter(|(name, _)| *name != "lo");
    let (mut rx, mut tx) = (None, None);
    for (_, net) in nets {
        let more = |sum: &mut Option<u64>, key: &str| {
            *sum = net[key]
                .as_u64()
                .map(|n| sum.unwrap_or(0).saturating_add(n))
                .or(*sum)
        };
        more(&mut rx, "rx_bytes");
        more(&mut tx, "tx_bytes");
    }
    Ok((rx, tx))
}
