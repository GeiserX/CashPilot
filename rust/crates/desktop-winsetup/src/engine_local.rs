//! Local Docker Desktop detection and named-pipe HTTP `/_ping` probing
//! (Go `internal/runtime/engine_local.go:11-78` and `engine_local_windows.go:10-27`).

use crate::engine_state::{REASON_ACCESS_DENIED, REASON_RUNNING, REASON_WINDOWS_CONTAINERS};
use std::io::{Read, Write};
use std::time::Duration;

pub const DOCKER_DESKTOP_WINDOWS_PIPE: &str = "dockerDesktopWindowsEngine";

/// Prefer the pipes named by Docker Desktop's own contexts, then try the default
/// pipe, which Docker Desktop can use in either container mode
/// (Go `internal/runtime/engine_local.go:15-19`).
pub const DOCKER_DESKTOP_PIPES: [&str; 3] = [
    "dockerDesktopLinuxEngine",
    DOCKER_DESKTOP_WINDOWS_PIPE,
    "docker_engine",
];

/// Docker Desktop's own context names (Go `internal/runtime/engine_local.go:23-28`).
fn is_docker_desktop_context(docker_context: &str) -> bool {
    matches!(
        docker_context.trim().to_ascii_lowercase().as_str(),
        "" | "default" | "desktop-linux" | "desktop-windows"
    )
}

/// Whether the engine reached is this PC's own Docker Desktop
/// (Go `runtime.LocalDockerDesktop`, `internal/runtime/engine_local.go:35-58`).
pub fn local_docker_desktop(docker_host: &str, docker_context: &str) -> bool {
    if !is_docker_desktop_context(docker_context) {
        return false;
    }
    let host = docker_host.trim();
    if host.is_empty() {
        return true;
    }
    let lower = host.to_ascii_lowercase();
    if !lower.starts_with("npipe://") {
        return false;
    }
    // npipe:////./pipe/<name>: "." is this machine.
    let without_scheme = lower.strip_prefix("npipe:").unwrap_or("");
    let trimmed = without_scheme.trim_start_matches('/');
    let Some(name) = trimmed.strip_prefix("./pipe/") else {
        return false;
    };
    DOCKER_DESKTOP_PIPES
        .iter()
        .any(|pipe| name.eq_ignore_ascii_case(pipe))
}

/// Outcome of pinging a single Docker Desktop named pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipePingResult {
    /// Pipe answered HTTP 200 to `GET /_ping` with the daemon's `Ostype` header
    /// (e.g. `"linux"` or `"windows"`).
    Ok { os_type: String },
    /// Pipe exists, but the current account received access denied (`fs.ErrPermission`).
    PermissionDenied,
    /// Pipe absent, non-200 status (e.g. 500 while VM is still starting), or I/O error.
    Unavailable,
}

/// Send `GET /_ping HTTP/1.1` over a connected stream (named pipe or in-memory test
/// stream), require HTTP 200, and extract the `Ostype` response header
/// (M1 + M2, matching Go `internal/runtime/engine_local_windows.go:16-27`).
pub fn http_ping_stream<S: Read + Write>(stream: &mut S) -> PipePingResult {
    const REQ: &[u8] = b"GET /_ping HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n";
    if stream.write_all(REQ).is_err() || stream.flush().is_err() {
        return PipePingResult::Unavailable;
    }
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    const MAX_HEADER_BYTES: usize = 8192;
    while buf.len() < MAX_HEADER_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    parse_ping_http_response(&buf)
}

/// Parse an HTTP/1.x response from `GET /_ping`: only status 200 succeeds,
/// returning the `Ostype` header value (trimmed). Any non-200 (such as 500 while
/// Docker Desktop's engine VM is starting) returns [`PipePingResult::Unavailable`].
pub fn parse_ping_http_response(raw: &[u8]) -> PipePingResult {
    let text = String::from_utf8_lossy(raw);
    let header_block = text.split("\r\n\r\n").next().unwrap_or(&text);
    let mut lines = header_block.split("\r\n");
    let Some(status_line) = lines.next() else {
        return PipePingResult::Unavailable;
    };
    let mut status_parts = status_line.split_whitespace();
    let Some(proto) = status_parts.next() else {
        return PipePingResult::Unavailable;
    };
    let Some(code) = status_parts.next() else {
        return PipePingResult::Unavailable;
    };
    if !proto.starts_with("HTTP/1.") || code != "200" {
        return PipePingResult::Unavailable;
    }
    let mut os_type = String::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("ostype")
        {
            os_type = val.trim().to_owned();
            break;
        }
    }
    PipePingResult::Ok { os_type }
}

/// Probe Docker Desktop's three local named pipes in Go's exact order
/// (Go `probeDockerDesktopPipes`, `internal/runtime/engine_local.go:60-78`).
pub fn probe_docker_desktop_pipes<F>(mut ping: F) -> &'static str
where
    F: FnMut(&str) -> PipePingResult,
{
    let mut denied = false;
    for pipe in DOCKER_DESKTOP_PIPES {
        let host = format!("npipe:////./pipe/{pipe}");
        match ping(&host) {
            PipePingResult::Ok { os_type } => {
                if pipe == DOCKER_DESKTOP_WINDOWS_PIPE || os_type.eq_ignore_ascii_case("windows") {
                    return REASON_WINDOWS_CONTAINERS;
                }
                return REASON_RUNNING;
            }
            PipePingResult::PermissionDenied => {
                denied = true;
            }
            PipePingResult::Unavailable => {}
        }
    }
    if denied {
        return REASON_ACCESS_DENIED;
    }
    ""
}

/// Probe Docker Desktop's own named pipes on Windows via real HTTP `GET /_ping`,
/// bounded per pipe by `per_pipe_timeout` (default 1 s in Go `engine_local.go:63`).
/// On non-Windows hosts this always returns `""`.
pub fn docker_desktop_engine_reason(per_pipe_timeout: Duration) -> &'static str {
    #[cfg(windows)]
    {
        probe_docker_desktop_pipes(|host| ping_named_pipe_windows(host, per_pipe_timeout))
    }
    #[cfg(not(windows))]
    {
        let _ = per_pipe_timeout;
        ""
    }
}

#[cfg(windows)]
fn ping_named_pipe_windows(host: &str, timeout: Duration) -> PipePingResult {
    use std::sync::mpsc;
    use std::thread;

    let Some(name) = host
        .strip_prefix("npipe:////./pipe/")
        .or_else(|| host.strip_prefix("npipe://./pipe/"))
    else {
        return PipePingResult::Unavailable;
    };
    let pipe_path = format!(r"\\.\pipe\{name}");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_path)
        {
            Ok(mut pipe) => http_ping_stream(&mut pipe),
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(5) =>
            {
                PipePingResult::PermissionDenied
            }
            Err(_) => PipePingResult::Unavailable,
        };
        let _ = tx.send(res);
    });
    rx.recv_timeout(timeout)
        .unwrap_or(PipePingResult::Unavailable)
}
