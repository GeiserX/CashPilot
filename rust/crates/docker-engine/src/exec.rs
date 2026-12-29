//! A command in the running containers of a service (Go `internal/runtime/exec.go`).

use crate::DockerEngine;
use crate::api::{check_status, encode_seg, list_managed_containers, map_transport_err};
use crate::session::{EngineSession, versioned_path};
use crate::transport::{HttpResponse, PinnedConnection};
use bytes::Bytes;
use cashpilot_desktop_app::ContainerError;
use http::{HeaderMap, Method};
use serde_json::{Value, json};
use std::time::Duration;

/// More than this is an error: a part of an answer could still look like a whole one.
const MAX_PRINTED: usize = 1 << 20;
/// The same with the 8 bytes that Docker puts before each piece, however small the pieces are.
const MAX_ANSWER: usize = 16 << 20;
const JSON: Option<&str> = Some("application/json");
/// How often Docker is asked for the exit code. It can come a moment after the output.
const ENDED_POLL: Duration = Duration::from_millis(50);

/// What the command did in one copy: what it printed, and its exit code.
#[derive(Debug)]
pub struct Ran {
    pub instance: u32,
    pub ended: Result<(String, i64), ContainerError>,
}

impl DockerEngine {
    /// Run `command` in each running container of `slug` that this app made, one after the other.
    /// Those behind a proxy are left out, as in every list of the copies. `limit` is for each.
    ///
    /// It can be dropped at any time, and waits for nothing then. Docker cannot end a command, so
    /// one that was started goes on in its container: it has to end by itself, and only read.
    pub async fn exec_running(
        &self,
        slug: &str,
        command: &[String],
        limit: Duration,
    ) -> Result<Vec<Ran>, ContainerError> {
        let session = self.open_engine_session().await?;
        let copies = list_managed_containers(&session).await;
        let mut all = Vec::new();
        for c in copies.iter().flatten() {
            if c.slug != slug || c.status != "running" {
                continue;
            }
            let ended =
                tokio::time::timeout(limit, exec(&session, &c.container_id, command, limit));
            let late = |_| {
                Err(ContainerError::Timeout(
                    "the command took too long".to_owned(),
                ))
            };
            all.push(Ran {
                instance: c.instance,
                ended: ended.await.unwrap_or_else(late),
            });
        }
        session.close().await;
        copies.map(|_| all)
    }
}

async fn exec(
    session: &EngineSession,
    container: &str,
    command: &[String],
    limit: Duration,
) -> Result<(String, i64), ContainerError> {
    let read = |resp: HttpResponse, what: &str| -> Result<Value, ContainerError> {
        check_status(&resp, what)?;
        serde_json::from_slice(&resp.body)
            .map_err(|e| ContainerError::Failed(format!("{what}: invalid JSON: {e}")))
    };
    let path = format!("/containers/{}/exec", encode_seg(container));
    let body = json!({"AttachStdout": true, "AttachStderr": true, "Cmd": command});
    let made = session.request(Method::POST, &path, Some(bytes(&body)), JSON, limit);
    let made = read(
        made.await.map_err(map_transport_err)?,
        "prepare the command",
    )?;
    let id = made["Id"].as_str().filter(|id| !id.is_empty());
    let id = id.ok_or_else(|| ContainerError::Failed("Docker gave no ID".to_owned()))?;
    let id = encode_seg(id);

    let printed = start(session, &id, limit).await?;
    let path = format!("/exec/{id}/json");
    loop {
        let now = session.request(Method::GET, &path, None, None, limit).await;
        let now = read(now.map_err(map_transport_err)?, "look at the command")?;
        if now["Running"] == false {
            let code = now["ExitCode"].as_i64().unwrap_or(-1);
            return Ok((printed, code));
        }
        tokio::time::sleep(ENDED_POLL).await;
    }
}

/// Start the command, and read what it prints until it ends. Docker closes the connection with
/// that, so it has one of its own. Another engine at the address would not know the ID.
async fn start(
    session: &EngineSession,
    id: &str,
    limit: Duration,
) -> Result<String, ContainerError> {
    let version = &session.engine_ref().api_version;
    let path = versioned_path(version, &format!("/exec/{id}/start"));
    let conn = PinnedConnection::connect(session.target()).await;
    let conn = conn.map_err(map_transport_err)?;
    let mut answer = Vec::new();
    // The rest is read and dropped.
    let mut keep = |part: &[u8]| {
        let room = MAX_ANSWER + 1 - answer.len();
        answer.extend_from_slice(&part[..part.len().min(room)]);
    };
    let body = Some(bytes(&json!({"Detach": false, "Tty": false})));
    let sent = conn.request_each_chunk(Method::POST, &path, body, JSON, &[], limit, &mut keep);
    let (status, _) = sent.await.map_err(map_transport_err)?;
    conn.close().await;
    let resp = HttpResponse {
        status,
        headers: HeaderMap::new(),
        body: answer.into(),
    };
    check_status(&resp, "run the command")?;
    printed(&resp.body).map_err(ContainerError::Failed)
}

/// What the command printed on both of its streams. An answer that broke off is an error, where
/// a log shows what there is: a part of a figure can look like a whole one.
fn printed(mut answer: &[u8]) -> Result<String, String> {
    if answer.len() > MAX_ANSWER {
        return Err(format!("Docker sent more than {MAX_ANSWER} bytes"));
    }
    let mut all = Vec::new();
    while !answer.is_empty() {
        let Some((head, rest)) = answer.split_first_chunk::<8>() else {
            return Err("the answer of Docker broke off".to_owned());
        };
        let [stream, 0, 0, 0, size @ ..] = *head else {
            return Err("the answer of Docker is not in its format".to_owned());
        };
        match stream {
            0..=2 => {}
            3 => return Err("Docker reported an error of its own".to_owned()),
            _ => return Err("the answer of Docker is not in its format".to_owned()),
        }
        let Some((piece, rest)) = rest.split_at_checked(u32::from_be_bytes(size) as usize) else {
            return Err("the answer of Docker broke off".to_owned());
        };
        if all.len() + piece.len() > MAX_PRINTED {
            return Err(format!("the command printed more than {MAX_PRINTED} bytes"));
        }
        all.extend_from_slice(piece);
        answer = rest;
    }
    Ok(String::from_utf8_lossy(&all).into_owned())
}

fn bytes(body: &Value) -> Bytes {
    Bytes::from(body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EndpointTarget, ResolveEnv, ResolvedEndpoint};
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One piece of an answer, on a stream of the command.
    fn piece(stream: u8, text: &[u8]) -> Vec<u8> {
        let size = (text.len() as u32).to_be_bytes();
        [&[stream, 0, 0, 0], &size[..], text].concat()
    }

    /// The next request: its path and its body.
    async fn request(stream: &mut tokio::net::TcpStream) -> Option<(String, Value)> {
        let (mut all, mut part) = (Vec::new(), [0; 4096]);
        loop {
            let text = String::from_utf8_lossy(&all).to_lowercase();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let size = head.split_once("content-length: ").map_or("0", |(_, n)| n);
                let size: usize = size.lines().next().unwrap().parse().unwrap();
                if body.len() >= size {
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    let body = &all[all.len() - size..];
                    return Some((path, serde_json::from_slice(body).unwrap_or_default()));
                }
            }
            let n = stream.read(&mut part).await.ok().filter(|n| *n > 0)?;
            all.extend_from_slice(&part[..n]);
        }
    }

    /// A Docker with one copy, where the command `read` gets this answer, or none ever. As the
    /// real one, it says nothing about the length of the answer, and closes the connection at its
    /// end. The exit code comes a moment later.
    async fn docker(said: Option<Vec<u8>>) -> DockerEngine {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let looks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let said = said.clone();
                let looks = std::sync::Arc::clone(&looks);
                tokio::spawn(async move {
                    while let Some((path, body)) = request(&mut stream).await {
                        let want = if path.ends_with("/exec") {
                            json!({"AttachStdout": true, "AttachStderr": true, "Cmd": ["read"]})
                        } else if path.ends_with("/start") {
                            json!({"Detach": false, "Tty": false})
                        } else {
                            Value::Null
                        };
                        if body != want {
                            let head = "HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n";
                            stream.write_all(head.as_bytes()).await.unwrap();
                            return;
                        }
                        if path.ends_with("/start") {
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n";
                            stream.write_all(head.as_bytes()).await.unwrap();
                            let Some(said) = said else {
                                return std::future::pending().await;
                            };
                            let _ = stream.write_all(&said).await;
                            return;
                        }
                        let body = if path.ends_with("/exec") {
                            json!({"Id": "e1"})
                        } else if path.contains("/exec/") {
                            let first =
                                looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                            json!({"Running": first, "ExitCode": if first { Value::Null } else { json!(3) }})
                        } else if path.contains("/containers/json") {
                            json!([{"Id": "c1", "Names": ["/cashpilot-a"], "State": "running", "Labels": {
                                "cashpilot.managed": "true", "cashpilot.runtime": "existing-docker",
                                "cashpilot.service": "a", "cashpilot.instance": "1",
                            }}])
                        } else {
                            json!({"ID": "ENGINE-1"})
                        };
                        let body = body.to_string();
                        let head = "HTTP/1.1 200 OK\r\napi-version: 1.45\r\ncontent-length:";
                        let all = format!("{head} {}\r\n\r\n{body}", body.len());
                        stream.write_all(all.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        let endpoint = ResolvedEndpoint {
            given: String::new(),
            target: EndpointTarget::Tcp {
                host: "127.0.0.1".to_owned(),
                port,
                base_path: String::new(),
                tls: None,
            },
            context: String::new(),
            api_version: String::new(),
            named: true,
        };
        DockerEngine::with_endpoint(endpoint, ResolveEnv::default())
    }

    async fn run(said: Option<Vec<u8>>, limit: Duration) -> Result<(String, i64), ContainerError> {
        let ran = docker(said).await;
        let ran = ran.exec_running("a", &["read".to_owned()], limit).await;
        let mut ran = ran.unwrap();
        assert_eq!((ran.len(), ran[0].instance), (1, 1));
        ran.remove(0).ended
    }

    const LONG: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn both_streams_are_read_to_their_end_and_the_exit_code_is_waited_for() {
        let said = [piece(1, b"out"), piece(2, b"err")].concat();
        assert_eq!(run(Some(said), LONG).await.unwrap(), ("outerr".into(), 3));
        assert_eq!(run(Some(vec![]), LONG).await.unwrap(), (String::new(), 3));
    }

    #[tokio::test]
    async fn an_answer_that_breaks_off_is_an_error_and_never_a_part() {
        let mut said = piece(1, &[b'1'; 152]);
        said.truncate(8 + 136);
        let why = run(Some(said), LONG).await.unwrap_err().to_string();
        assert!(why.contains("broke off"), "{why}");
    }

    #[test]
    fn only_whole_pieces_of_the_two_streams_are_an_answer() {
        let whole = piece(1, b"12");
        assert_eq!(printed(&whole).unwrap(), "12");
        let after = |bad: &[u8]| printed(&[&whole, bad].concat()).unwrap_err();
        for cut in 1..8 {
            assert!(after(&whole[..cut]).contains("broke off"), "{cut}");
        }
        assert!(after(&whole[..9]).contains("broke off"));
        assert!(after(&piece(3, b"no such file")).contains("error of its own"));
        for bad in [piece(4, b"3"), vec![1, 0, 7, 0, 0, 0, 0, 1, b'3']] {
            assert!(after(&bad).contains("not in its format"), "{bad:?}");
        }
        // Without any head, as a container with a terminal sends it.
        assert!(printed(b"{\"ether\": 1.5}").is_err());
    }

    #[test]
    fn the_limit_is_for_what_the_command_printed() {
        let full = [b'1'; MAX_PRINTED];
        let one = piece(1, &full);
        let many = piece(2, b"1").repeat(MAX_PRINTED);
        for said in [&one, &many] {
            assert_eq!(printed(said).unwrap().len(), MAX_PRINTED);
            let over = printed(&[&said[..], &piece(1, b"1")].concat());
            assert!(over.unwrap_err().contains("printed more than 1048576"));
        }
        // Pieces with nothing in them.
        let empty = piece(1, b"").repeat(MAX_ANSWER / 8);
        assert_eq!(printed(&empty).unwrap(), "");
        let over = printed(&[empty, piece(1, b"")].concat());
        assert!(over.unwrap_err().contains("sent more than 16777216"));
    }

    #[tokio::test]
    async fn the_limits_hold_for_an_answer_from_docker() {
        let full = piece(1, &[b'1'; MAX_PRINTED]);
        let ran = run(Some(full), LONG).await.unwrap();
        assert_eq!((ran.0.len(), ran.1), (MAX_PRINTED, 3));
        let empty = piece(1, b"").repeat(MAX_ANSWER / 8 + 2);
        let why = run(Some(empty), LONG).await.unwrap_err().to_string();
        assert!(why.contains("sent more than 16777216"), "{why}");
    }

    #[tokio::test]
    async fn a_command_without_an_end_has_only_its_time() {
        let began = Instant::now();
        let ran = run(None, Duration::from_millis(300)).await;
        assert!(matches!(ran, Err(ContainerError::Timeout(_))), "{ran:?}");
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
