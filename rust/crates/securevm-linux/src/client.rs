//! Desktop's own look at the guest's worker: two reads over the link to the VM, with the key root
//! made. The address comes from root's `install.json` alone, never from the guest.

use crate::files::Install;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// For both reads together.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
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
}

/// What the page needs of one entry of `GET /api/containers`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Container {
    pub slug: String,
    pub name: String,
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
        },
        containers,
    })
}

/// One request on its own connection: no proxy and no redirect, and only a 200 counts. HTTP/1.0,
/// so the answer comes in one piece.
fn get<T: DeserializeOwned>(
    target: &Target,
    path: &str,
    key: &str,
    until: Instant,
) -> Result<T, String> {
    let show = |e: std::io::Error| format!("GET {path}: {e}");
    let left = || {
        until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| format!("GET {path}: no answer in time"))
    };
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).map_err(show)?;
    if let Some(device) = target.device {
        bind_device(&socket, device).map_err(show)?;
    }
    socket
        .bind(&SocketAddr::from((target.source, 0)).into())
        .map_err(show)?;
    socket
        .connect_timeout(&SocketAddr::V4(target.worker).into(), left()?)
        .map_err(show)?;
    socket.set_write_timeout(Some(left()?)).map_err(show)?;
    let mut stream = std::net::TcpStream::from(socket);
    let request = format!(
        "GET {path} HTTP/1.0\r\nHost: {}\r\nAuthorization: Bearer {key}\r\nAccept: application/json\r\n\r\n",
        target.worker
    );
    stream.write_all(request.as_bytes()).map_err(show)?;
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
            return Err(format!(
                "GET {path} answered more than {MAX_REPLY_BYTES} bytes"
            ));
        }
    }
    let end = reply.windows(4).position(|w| w == b"\r\n\r\n");
    let end = end.ok_or_else(|| format!("GET {path}: no HTTP answer"))?;
    let head = String::from_utf8_lossy(&reply[..end]);
    let first = head.lines().next().unwrap_or_default();
    if !first.starts_with("HTTP/1.") || first.split(' ').nth(1) != Some("200") {
        return Err(format!("GET {path} answered {first:?}"));
    }
    // A body that was cut short does not parse.
    serde_json::from_slice(&reply[end + 4..]).map_err(|e| format!("GET {path}: {e}"))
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
