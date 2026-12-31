//! What Desktop says to the guest's worker, over the link to the VM and with the key root made: two
//! reads for the page, and the few calls that put an earner in the VM or take it out. The address
//! comes from root's `install.json` alone, never from the guest.

use crate::files::Install;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::securevm::VmDeploy;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// For both reads together.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For one question about one container, which the worker asks Docker.
const STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Docker gives the earner 30 s to stop.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(60);
const WORKER_PORT: u16 = 8081;
/// The end of the link on this computer.
const LINK: &str = "cpvm-host";
const MAX_REPLY_BYTES: u64 = 1 << 20;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkerError {
    /// The key is not the one root made, so it is not sent.
    BadKey(String),
    Other(String),
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::BadKey(why) | Self::Other(why)) = self;
        f.write_str(why)
    }
}

/// The one address that gets the key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub worker: SocketAddrV4,
    pub source: Ipv4Addr,
    /// The device that the connection must use. A VPN cannot send it elsewhere, and without the
    /// device no byte leaves.
    pub device: Option<&'static str>,
}

impl Target {
    /// `worker_url` and `net_base` must agree as `derive_net` of the script makes them.
    pub fn of(install: &Install) -> Result<Self, String> {
        let base = &install.net_base;
        let bad = || format!("install.json: net_base {base:?} is not 10.x.y");
        let source: Ipv4Addr = format!("{base}.5").parse().map_err(|_| bad())?;
        let worker: Ipv4Addr = format!("{base}.6").parse().map_err(|_| bad())?;
        if worker.octets()[0] != 10 {
            return Err(bad());
        }
        let worker = SocketAddrV4::new(worker, WORKER_PORT);
        if install.worker_url != format!("http://{worker}") {
            return Err("install.json: worker_url does not match net_base".into());
        }
        Ok(Self {
            worker,
            source,
            device: Some(LINK),
        })
    }
}

/// What the page needs of `GET /api/status`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerStatus {
    pub docker: bool,
    /// The names of the devices in the VM come from it.
    pub client_id: String,
}

/// What the page needs of one entry of `GET /api/containers`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Container {
    pub slug: String,
    pub name: String,
    /// As Docker says it: "running", "exited".
    #[serde(default)]
    pub status: String,
}

/// One look at the worker. The list is `Err` alone when only that read failed.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: WorkerStatus,
    pub containers: Result<Vec<Container>, String>,
}

/// Read for each look; nothing keeps a copy. Root makes the file 0400 for this user, with exactly
/// 43 base64url characters.
fn read_key(path: &Path, uid: u32) -> Result<String, String> {
    let show = |e: std::io::Error| format!("worker.key: {e}");
    let meta = std::fs::symlink_metadata(path).map_err(show)?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err("worker.key is not a private file of this user".into());
    }
    let mut key = String::new();
    let file = std::fs::File::open(path).map_err(show)?;
    file.take(64).read_to_string(&mut key).map_err(show)?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if key.len() != 43 || !key.bytes().all(plain) {
        return Err("worker.key does not hold a key".into());
    }
    Ok(key)
}

pub fn ask(target: &Target, key_file: &Path, uid: u32) -> Result<Answer, WorkerError> {
    #[derive(Deserialize)]
    struct Status {
        client_id: String,
        docker_available: bool,
    }
    let until = Instant::now() + READ_TIMEOUT;
    let key = read_key(key_file, uid).map_err(WorkerError::BadKey)?;
    let status: Status = get(target, "/api/status", &key, until).map_err(WorkerError::Other)?;
    if status.client_id.is_empty() {
        return Err(WorkerError::Other(
            "the worker's status has no client_id".into(),
        ));
    }
    let containers =
        get::<Vec<Container>>(target, "/api/containers", &key, until).and_then(|all| {
            // One entry that is not a container of CashPilotClub refuses the list: it is never dropped
            // in silence.
            let odd =
                |c: &&Container| c.slug.is_empty() || c.name != format!("cashpilot-{}", c.slug);
            match all.iter().find(odd) {
                Some(c) => Err(format!("container {:?} has an odd name", c.name)),
                None => Ok(all),
            }
        });
    Ok(Answer {
        status: WorkerStatus {
            docker: status.docker_available,
            client_id: status.client_id,
        },
        containers,
    })
}

/// Whether the VM has the container of a service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Presence {
    Absent,
    There,
    /// The worker cannot tell, so nothing may be sent to it.
    TooOld,
}

/// Read from Docker in the VM now: the list of [`ask`] can be ten minutes old.
pub fn presence(
    target: &Target,
    key_file: &Path,
    uid: u32,
    slug: &str,
) -> Result<Presence, WorkerError> {
    #[derive(Deserialize)]
    struct State {
        exists: bool,
        #[serde(default)]
        expected_container: String,
    }
    let key = read_key(key_file, uid).map_err(WorkerError::BadKey)?;
    let other = WorkerError::Other;
    let path = format!("/api/containers/{slug}/deploy-checked");
    let until = Instant::now() + STATE_TIMEOUT;
    let (code, body) =
        exchange(target, "GET", &path, &key, None, until).map_err(|e| other(e.why))?;
    match code {
        200 => {}
        404 | 405 => return Ok(Presence::TooOld),
        code => return Err(other(format!("GET {path} answered {code}"))),
    }
    let state: State =
        serde_json::from_slice(&body).map_err(|e| other(format!("GET {path}: {e}")))?;
    match (state.exists, state.expected_container.as_str()) {
        (_, "") => Ok(Presence::TooOld),
        (false, "none") => Ok(Presence::Absent),
        (true, id) if is_container_id(id) => Ok(Presence::There),
        _ => Err(other(format!("GET {path} does not agree with itself"))),
    }
}

fn is_container_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A deploy that did not end well.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeployError {
    BadKey(String),
    /// The worker made no container.
    Refused(String),
    /// Nobody knows whether it did.
    Unknown(String),
}

/// Makes and starts the container of `slug`, and never replaces one: the body says so.
pub fn deploy(
    target: &Target,
    key_file: &Path,
    uid: u32,
    slug: &str,
    deploy: &VmDeploy,
) -> Result<(), DeployError> {
    #[derive(Deserialize)]
    struct Done {
        status: String,
        container_id: String,
    }
    let key = read_key(key_file, uid).map_err(DeployError::BadKey)?;
    let path = format!("/api/containers/{slug}/deploy-checked");
    let until = Instant::now() + deploy.timeout;
    let body = Some(deploy.body.as_slice());
    let (code, body) = exchange(target, "POST", &path, &key, body, until).map_err(|e| {
        if e.sent {
            DeployError::Unknown(e.why)
        } else {
            DeployError::Refused(e.why)
        }
    })?;
    match code {
        200 => match serde_json::from_slice::<Done>(&body) {
            Ok(done) if done.status == "deployed" && is_container_id(&done.container_id) => Ok(()),
            _ => Err(DeployError::Unknown(say("go.linuxvm.badContainerID", &[]))),
        },
        400..=499 => Err(DeployError::Refused(refusal(code, &body, &deploy.hide))),
        _ => Err(DeployError::Unknown(refusal(code, &body, &deploy.hide))),
    }
}

/// The worker's own words, without what `hide` holds: it can repeat a value that it refused.
fn refusal(code: u16, body: &[u8], hide: &[String]) -> String {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let detail = &body["detail"];
    let words = detail.as_str().or_else(|| detail["message"].as_str());
    let mut words = words.unwrap_or_default().to_owned();
    // The longest first: a short one can be a part of it.
    let mut hide: Vec<&String> = hide.iter().filter(|v| v.len() >= 4).collect();
    hide.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for value in hide {
        words = words.replace(value.as_str(), "***");
    }
    match one_line(&words) {
        words if words.is_empty() => format!("HTTP {code}"),
        words => words,
    }
}

/// A text of the guest as one line that a page can show.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().filter(|c| !c.is_control()).take(300).collect()
}

/// What the worker answered to a removal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Removal {
    Done,
    /// The service is gone, and something of it may be left.
    Partly(String),
    /// Any answer but 200.
    Code(u16),
}

pub fn remove(
    target: &Target,
    key_file: &Path,
    uid: u32,
    slug: &str,
) -> Result<Removal, WorkerError> {
    let key = read_key(key_file, uid).map_err(WorkerError::BadKey)?;
    let path = format!("/api/containers/{slug}");
    let until = Instant::now() + REMOVE_TIMEOUT;
    let (code, body) = exchange(target, "DELETE", &path, &key, None, until)
        .map_err(|e| WorkerError::Other(e.why))?;
    if code != 200 {
        return Ok(Removal::Code(code));
    }
    let body: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| WorkerError::Other(format!("DELETE {path}: {e}")))?;
    let left = &body["proxied_error"];
    Ok(match (body["status"].as_str(), left.is_null()) {
        (Some("removed"), true) => Removal::Done,
        _ => Removal::Partly(match one_line(left.as_str().unwrap_or_default()) {
            words if words.is_empty() => "?".to_owned(),
            words => words,
        }),
    })
}

/// A read: only a 200 counts.
fn get<T: DeserializeOwned>(
    target: &Target,
    path: &str,
    key: &str,
    until: Instant,
) -> Result<T, String> {
    let (code, body) = exchange(target, "GET", path, key, None, until).map_err(|e| e.why)?;
    if code != 200 {
        return Err(format!("GET {path} answered {code}"));
    }
    // A body that was cut short does not parse.
    serde_json::from_slice(&body).map_err(|e| format!("GET {path}: {e}"))
}

/// Why there is no answer.
struct NoAnswer {
    why: String,
    /// The worker may have got the request.
    sent: bool,
}

/// One request on its own connection, with no proxy and no redirect. HTTP/1.0, so the answer comes
/// in one piece.
fn exchange(
    target: &Target,
    method: &str,
    path: &str,
    key: &str,
    body: Option<&[u8]>,
    until: Instant,
) -> Result<(u16, Vec<u8>), NoAnswer> {
    let mut sent = false;
    talk(target, method, path, key, body, until, &mut sent).map_err(|why| NoAnswer {
        why: format!("{method} {path}: {why}"),
        sent,
    })
}

fn talk(
    target: &Target,
    method: &str,
    path: &str,
    key: &str,
    body: Option<&[u8]>,
    until: Instant,
    sent: &mut bool,
) -> Result<(u16, Vec<u8>), String> {
    let late = || "no answer in time".to_owned();
    let show = |e: std::io::Error| match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => late(),
        _ => e.to_string(),
    };
    let left = || {
        until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(late)
    };
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).map_err(show)?;
    if let Some(device) = target.device {
        bind_device(&socket, device).map_err(show)?;
    }
    socket
        .bind(&SocketAddr::from((target.source, 0)).into())
        .map_err(show)?;
    socket
        .connect_timeout(
            &SocketAddr::V4(target.worker).into(),
            left()?.min(CONNECT_TIMEOUT),
        )
        .map_err(show)?;
    socket.set_write_timeout(Some(left()?)).map_err(show)?;
    let mut stream = std::net::TcpStream::from(socket);
    let content = body.map_or_else(String::new, |body| {
        let length = body.len();
        format!("Content-Type: application/json\r\nContent-Length: {length}\r\n")
    });
    let head = format!(
        "{method} {path} HTTP/1.0\r\nHost: {}\r\nAuthorization: Bearer {key}\r\nAccept: application/json\r\n{content}\r\n",
        target.worker
    );
    *sent = true;
    stream.write_all(head.as_bytes()).map_err(show)?;
    stream.write_all(body.unwrap_or_default()).map_err(show)?;
    let mut reply = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        // Before each read, so a guest that sends one byte at a time cannot hold the page.
        stream.set_read_timeout(Some(left()?)).map_err(show)?;
        let n = stream.read(&mut chunk).map_err(show)?;
        if n == 0 {
            break;
        }
        reply.extend_from_slice(&chunk[..n]);
        if reply.len() as u64 > MAX_REPLY_BYTES {
            return Err(format!("it answered more than {MAX_REPLY_BYTES} bytes"));
        }
    }
    let end = reply.windows(4).position(|w| w == b"\r\n\r\n");
    let end = end.ok_or("no HTTP answer")?;
    let head = String::from_utf8_lossy(&reply[..end]);
    let mut first = head.lines().next().unwrap_or_default().split(' ');
    let http = first.next().is_some_and(|v| v.starts_with("HTTP/1."));
    let code = first.next().and_then(|code| code.parse::<u16>().ok());
    let code = code.filter(|_| http).ok_or("no HTTP answer")?;
    Ok((code, reply[end + 4..].to_vec()))
}

#[cfg(target_os = "linux")]
fn bind_device(socket: &Socket, device: &str) -> std::io::Result<()> {
    socket.bind_device(Some(device.as_bytes()))
}

/// Only Linux has the VM.
#[cfg(not(target_os = "linux"))]
fn bind_device(_: &Socket, _: &str) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
